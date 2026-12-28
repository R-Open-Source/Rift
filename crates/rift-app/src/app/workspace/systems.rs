//! Discover only open terminals. Rendering the catalog never starts a connection.
use super::*;
use rift_desktop::{SshLink, host_system::HostSystem};
use sha2::{Digest, Sha256};
use std::sync::Weak;

pub(super) struct Observation {
    link: Weak<SshLink>,
    system: Option<HostSystem>,
    pub(super) initial_rtt: Option<Duration>,
}

// Keep local display hints out of connection exports. A rename preserves a
// hint, while changing the account, host, port or route invalidates it.
pub(super) fn destination(profile: &ConnectionProfile) -> Option<String> {
    let ConnectionConfig::Ssh(ssh) = &profile.config else {
        return None;
    };
    let mut hash = Sha256::new();
    for field in [
        ssh.host.as_str(),
        &ssh.port.to_string(),
        &ssh.username,
        ssh.jump_host.as_deref().unwrap_or_default(),
        ssh.jump_profile_id.as_deref().unwrap_or_default(),
    ] {
        hash.update(field.as_bytes());
        hash.update([0]);
    }
    Some(format!("{:x}", hash.finalize()))
}

impl RiftApp {
    pub(super) fn local_glyph(&self) -> Icon {
        HostSystem::local().map_or(Icon::Terminal, Icon::System)
    }

    pub(super) fn profile_glyph(&self, profile: &ConnectionProfile) -> Icon {
        if profile.kind() == ProtocolKind::LocalTerminal {
            return self.local_glyph();
        }
        destination(profile)
            .and_then(|key| self.settings.settings().ssh_systems.get(&key))
            .and_then(|id| HostSystem::from_id(id))
            .map_or_else(|| Icon::protocol(profile.kind()), Icon::System)
    }

    pub(super) fn tab_glyph(&self, tab: &WorkspaceTab) -> Icon {
        if tab.remote().is_some() {
            return Icon::Devices;
        }
        if let Some(system) = self.ui.systems.get(&tab.id).and_then(|s| s.system) {
            return Icon::System(system);
        }
        if let Some(profile) = &tab.source_profile {
            return self.profile_glyph(profile);
        }
        if matches!(tab.kind, TabKind::LocalTerminal { ssh: None, .. }) {
            return self.local_glyph();
        }
        Icon::protocol(tab.protocol())
    }

    pub(in crate::app) fn prune_system_hints(&mut self) -> bool {
        let settings = self.settings.settings_mut();
        if settings.ssh_systems.is_empty() && settings.ssh_hardware.is_empty() {
            return false;
        }
        let active = self
            .store
            .profiles()
            .iter()
            .filter_map(destination)
            .collect::<std::collections::BTreeSet<_>>();
        let before = settings.ssh_systems.len() + settings.ssh_hardware.len();
        settings.ssh_systems.retain(|k, _| active.contains(k));
        settings.ssh_hardware.retain(|k, _| active.contains(k));
        before != settings.ssh_systems.len() + settings.ssh_hardware.len()
    }

    pub(super) fn observe_terminal_systems(&mut self, cx: &mut Context<Self>) {
        self.ui
            .systems
            .retain(|_, observation| observation.link.strong_count() != 0);
        for tab in &self.tabs {
            let TabKind::LocalTerminal {
                ssh: Some(link), ..
            } = &tab.kind
            else {
                continue;
            };
            let id = tab.id;
            let token = Arc::downgrade(link);
            if self
                .ui
                .systems
                .get(&id)
                .is_some_and(|seen| seen.link.ptr_eq(&token))
            {
                continue;
            }
            #[cfg(unix)]
            let Some(socket) = link.socket().map(std::path::Path::to_owned) else {
                continue;
            };
            self.ui.systems.insert(
                id,
                Observation {
                    link: token.clone(),
                    system: None,
                    initial_rtt: None,
                },
            );
            cx.spawn(async move |this, cx| {
                #[cfg(unix)]
                let detected = cx
                    .background_executor()
                    .spawn(async move { rift_desktop::host_hardware::from_ssh_master(&socket) })
                    .await;
                #[cfg(not(unix))]
                let detected: Option<rift_desktop::host_hardware::Identification> = None;
                // Windows OpenSSH has no control socket. Shell-only servers
                // may also reject exec. Inspect only the initial login banner.
                let attempts = if cfg!(unix) { 1 } else { 60 };
                for n in 0..attempts {
                    if n > 0 {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                    }
                    let done = this.update(cx, |app, cx| {
                        let Some(tab) = app.tabs.iter().find(|t| t.id == id) else {
                            return true;
                        };
                        let TabKind::LocalTerminal {
                            session,
                            ssh: Some(current),
                            ..
                        } = &tab.kind
                        else {
                            return true;
                        };
                        if !token.ptr_eq(&Arc::downgrade(current)) || !session.is_alive() {
                            return true;
                        }
                        let Some(system) = detected.as_ref().and_then(|d| d.system).or_else(|| {
                            HostSystem::login_banner(&session.read_text(Some(24)).ok()?)
                        }) else {
                            return false;
                        };
                        let Some(seen) = app.ui.systems.get_mut(&id) else {
                            return true;
                        };
                        seen.system = Some(system);
                        seen.initial_rtt = detected.as_ref().and_then(|d| d.initial_rtt);
                        if let Some(profile) = &tab.source_profile
                            && app
                                .store
                                .get(&profile.id)
                                .is_some_and(|p| p.config == profile.config)
                            && let Some(key) = destination(profile)
                        {
                            let settings = app.settings.settings_mut();
                            let mut changed = settings.ssh_systems.get(&key).map(String::as_str)
                                != Some(system.id());
                            if changed {
                                settings
                                    .ssh_systems
                                    .insert(key.clone(), system.id().to_owned());
                                settings.ssh_hardware.remove(&key);
                            }
                            if let Some(result) = &detected
                                && result.hardware != rift_core::HostHardware::default()
                                && settings.ssh_hardware.get(&key) != Some(&result.hardware)
                            {
                                settings.ssh_hardware.insert(key, result.hardware.clone());
                                changed = true;
                            }
                            if changed {
                                app.persist_settings();
                            }
                        }
                        cx.notify();
                        true
                    });
                    if !matches!(done, Ok(false)) {
                        break;
                    }
                }
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_icons_follow_the_login_not_the_label() {
        let mut p = parse_quick_uri("ssh://dev@build.example:2222").unwrap();
        let key = destination(&p).unwrap();
        p.name = "Windows".into();
        assert_eq!(destination(&p).as_deref(), Some(key.as_str()));
        assert!(!key.contains("build.example"));
        if let ConnectionConfig::Ssh(s) = &mut p.config {
            s.jump_host = Some("relay@edge.example".into());
        }
        assert_ne!(destination(&p), Some(key));
    }
}

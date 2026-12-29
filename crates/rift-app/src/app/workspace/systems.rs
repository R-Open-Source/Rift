//! Discover only open terminals. Rendering the catalog never starts a connection.
use super::*;
use rift_desktop::{SshLink, host_system::HostSystem};
use sha2::{Digest, Sha256};
use std::sync::Weak;

pub(super) struct Observation {
    link: Weak<SshLink>,
    system: Option<HostSystem>,
    pub(super) pending: bool,
    pub(super) refresh_failed: bool,
}

fn cached_hardware(
    previous: Option<&rift_core::HostHardware>,
    identified: &rift_desktop::host_hardware::Identification,
) -> rift_core::HostHardware {
    let mut data = if identified.hardware == Default::default() {
        previous.cloned().unwrap_or_default()
    } else {
        identified.hardware.clone()
    };
    data.last_rtt_ms = identified
        .initial_rtt
        .and_then(|t| u32::try_from(t.as_millis()).ok())
        .or_else(|| previous.and_then(|d| d.last_rtt_ms));
    data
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
        self.ui
            .last_identification
            .retain(|k, _| active.contains(k));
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
            let Some(login) = link.session().cloned() else {
                continue;
            };
            self.ui.systems.insert(
                id,
                Observation {
                    link: token.clone(),
                    system: None,
                    pending: true,
                    refresh_failed: false,
                },
            );
            Self::identify_ssh(id, login, token, false, cx);
        }
    }

    // Offer refresh only for the same saved destination and a live shell.
    // Use the latest session, independent of tab drag order.
    pub(super) fn hardware_source(
        &self,
        profile: &ConnectionProfile,
    ) -> Option<(u64, &Observation)> {
        self.tabs
            .iter()
            .filter_map(|tab| {
                let source = tab.source_profile.as_ref()?;
                if source.id != profile.id || source.config != profile.config {
                    return None;
                }
                tab.ssh_session()?;
                let observation = self.ui.systems.get(&tab.id)?;
                observation
                    .link
                    .ptr_eq(&Arc::downgrade(tab.ssh_transport()?))
                    .then_some((tab.id, observation))
            })
            .max_by_key(|(id, _)| *id)
    }

    pub(super) fn refresh_hardware(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else {
            return;
        };
        let Some(login) = tab.ssh_session().cloned() else {
            return;
        };
        let Some(link) = tab.ssh_transport() else {
            return;
        };
        let token = Arc::downgrade(link);
        let Some(seen) = self.ui.systems.get_mut(&id) else {
            return;
        };
        if seen.pending || !token.ptr_eq(&seen.link) {
            return;
        }
        seen.pending = true;
        seen.refresh_failed = false;
        Self::identify_ssh(id, login, token, true, cx);
        cx.notify();
    }

    fn identify_ssh(
        id: u64,
        login: rift_desktop::SshSessionRef,
        token: Weak<SshLink>,
        refresh: bool,
        cx: &mut Context<Self>,
    ) {
        let started = std::time::Instant::now();

        cx.spawn(async move |this, cx| {
            let mut detected = cx
                .background_executor()
                .spawn(async move { rift_desktop::host_hardware::from_ssh(&login) })
                .await;
            let _ = this.update(cx, |app, cx| {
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
                let Some(seen) = app.ui.systems.get_mut(&id) else {
                    return true;
                };
                if !seen.link.ptr_eq(&token) {
                    return true;
                }
                seen.pending = false;
                cx.notify();
                if refresh {
                    // A manual inventory must not change the last login RTT.
                    let Some(result) = detected
                        .as_mut()
                        .filter(|data| data.hardware != Default::default())
                    else {
                        seen.refresh_failed = true;
                        return true;
                    };
                    result.initial_rtt = None;
                }
                let Some(system) = detected
                    .as_ref()
                    .and_then(|d| d.system)
                    .or_else(|| HostSystem::login_banner(&session.read_text(Some(24)).ok()?))
                else {
                    return false;
                };
                seen.system = Some(system);
                if let Some(profile) = &tab.source_profile
                    && app
                        .store
                        .get(&profile.id)
                        .is_some_and(|p| p.config == profile.config)
                    && let Some(key) = destination(profile)
                {
                    // A slow response from an older tab must not supersede a later login.
                    let latest = app
                        .ui
                        .last_identification
                        .entry(key.clone())
                        .or_insert(started);
                    if started < *latest {
                        return true;
                    }
                    *latest = started;
                    let settings = app.settings.settings_mut();
                    let mut changed =
                        settings.ssh_systems.get(&key).map(String::as_str) != Some(system.id());
                    if changed {
                        settings
                            .ssh_systems
                            .insert(key.clone(), system.id().to_owned());
                        settings.ssh_hardware.remove(&key);
                    }
                    if let Some(result) = &detected {
                        let previous = settings.ssh_hardware.get(&key);
                        let data = cached_hardware(previous, result);
                        if data != Default::default() && previous != Some(&data) {
                            settings.ssh_hardware.insert(key, data);
                            changed = true;
                        }
                    }
                    if changed {
                        app.persist_settings();
                    }
                }
                true
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_belongs_to_the_last_measured_connection_not_the_active_tab() {
        use rift_desktop::host_hardware::Identification;
        let mut probe = Identification {
            initial_rtt: Some(Duration::from_millis(285)),
            ..Default::default()
        };
        let old = cached_hardware(None, &probe);
        assert_eq!(old.last_rtt_ms, Some(285));
        probe.initial_rtt = Some(Duration::from_millis(61));
        let updated = cached_hardware(Some(&old), &probe);
        assert_eq!(updated.last_rtt_ms, Some(61));
        probe.initial_rtt = None;
        probe.hardware.cpu = "Ryzen 9 9950X".into();
        let no_reply = cached_hardware(Some(&updated), &probe);
        assert_eq!(no_reply.last_rtt_ms, Some(61));
        assert_eq!(no_reply.cpu, "Ryzen 9 9950X");
        assert_eq!(cached_hardware(None, &probe).last_rtt_ms, None);
    }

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

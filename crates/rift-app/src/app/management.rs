//! SSH tools use an existing authenticated session. Only the rule definition
//! is persisted. A login_ref or an "active" status never survives an app restart.
mod forward_view;
mod key_preview;
mod keychain;
mod personal;
mod reveal;

use super::*;
use gpui::FontWeight;
use rift_core::{ForwardKind, ForwardRule};
use rift_desktop::LoginKey;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Management {
    draft: Option<Draft>,
    preferred_session: Option<u64>,
    running: BTreeMap<u64, Running>,
    busy: BTreeSet<u64>,
    waiting: BTreeMap<u64, u64>,
    error: Option<String>,
    deleting: Option<u64>,
    pub(super) credential_query: String,
    personal: Option<personal::PersonalLogin>,
    credential_scroll: gpui::ScrollHandle,
    revealed: Option<reveal::Revealed>,
    forgetting: Option<LoginKey>,
    key_preview: Option<key_preview::KeyPreview>,
    pub(super) credential_error: Option<String>,
    pub(super) remove_identity: Option<String>,
    pub(super) removing_identities: BTreeSet<String>,
    pub(super) copied_key: Option<PathBuf>,
    pub(super) local_keys: BTreeMap<PathBuf, String>,
    pub(super) public_key_dir: Option<PathBuf>,
    pub(super) cleanup: Vec<ConnectionProfile>,
}
#[derive(Clone)]
struct Running {
    tab: u64,
    link: Arc<rift_desktop::SshLink>,
    rule: ForwardRule,
}

impl Running {
    fn attached(&self, tabs: &[WorkspaceTab]) -> bool {
        self.link.session().is_some()
            && tabs.iter().any(|t| {
                t.id == self.tab
                    && t.ssh_transport()
                        .is_some_and(|link| Arc::ptr_eq(link, &self.link))
            })
    }
}
struct Draft {
    id: Option<u64>,
    kind: ForwardKind,
    name: String,
    gateway: Option<Gateway>,
    choosing: bool,
    bind_host: String,
    bind_port: String,
    target_host: String,
    target_port: String,
}
#[derive(Clone)]
struct Gateway {
    profile: ConnectionProfile,
    session: Option<u64>,
}
impl Gateway {
    fn matches(&self, rule: &ForwardRule) -> bool {
        self.profile.id == rule.profile_id && self.profile.endpoint_summary() == rule.ssh_endpoint
    }
}
impl Draft {
    fn rule(&self, id: u64) -> Result<ForwardRule, String> {
        let Some(host) = &self.gateway else {
            return Err("请选择 SSH 主机".into());
        };
        let port = |s: &str, field: &str| {
            s.trim()
                .parse::<u16>()
                .ok()
                .filter(|&n| n != 0)
                .ok_or_else(|| format!("{field}应在 1 到 65535 之间"))
        };
        let host_text = |s: &str| {
            let s = s.trim();
            s.strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or(s)
                .to_owned()
        };
        let bind_port = port(&self.bind_port, "监听端口")?;
        let dynamic = self.kind == ForwardKind::Dynamic;
        let rule = ForwardRule {
            id,
            profile_id: host.profile.id.clone(),
            ssh_endpoint: host.profile.endpoint_summary(),
            name: if self.name.trim().is_empty() {
                format!("{} · {bind_port}", self.kind.label())
            } else {
                self.name.trim().into()
            },
            kind: self.kind,
            bind_host: host_text(&self.bind_host),
            bind_port,
            target_host: if dynamic {
                String::new()
            } else {
                host_text(&self.target_host)
            },
            target_port: if dynamic {
                0
            } else {
                port(&self.target_port, "目标端口")?
            },
        };
        rule.validate().map_err(|e| e.to_string())?;
        Ok(rule)
    }
}
impl Management {
    pub(super) fn field_mut(&mut self, target: FocusedTarget) -> Option<&mut String> {
        let draft = self.draft.as_mut()?;
        Some(match target {
            FocusedTarget::ForwardName => &mut draft.name,
            FocusedTarget::BindHost => &mut draft.bind_host,
            FocusedTarget::BindPort => &mut draft.bind_port,
            FocusedTarget::TargetHost => &mut draft.target_host,
            FocusedTarget::TargetPort => &mut draft.target_port,
            _ => return None,
        })
    }
    pub(super) fn blocks_restart(&self) -> bool {
        self.draft.is_some()
            || !self.removing_identities.is_empty()
            || !self.busy.is_empty()
            || !self.waiting.is_empty()
    }

    pub(super) fn active_rule_ids(&self) -> Vec<u64> {
        self.running.keys().copied().collect()
    }

    pub(super) fn active_count(&self) -> usize {
        self.running.len()
    }
    fn locked(&self, id: u64) -> bool {
        self.running.contains_key(&id) || self.busy.contains(&id) || self.waiting.contains_key(&id)
    }
}

impl RiftApp {
    fn show_tool(&mut self, kind: TabKind, title: &str) {
        if let Some(index) = self
            .tabs
            .iter()
            .position(|t| std::mem::discriminant(&t.kind) == std::mem::discriminant(&kind))
        {
            self.select_tab(index);
        } else {
            let id = self.alloc_tab_id();
            self.tabs.push(WorkspaceTab {
                id,
                title: title.into(),
                kind,
                source_profile: None,
                loading: None,
                operation_id: 0,
                alias: None,
            });
            self.select_tab(self.tabs.len() - 1);
        }
        self.focused_target = FocusedTarget::None;
        self.status_message.clear();
    }
    pub fn open_port_forwards(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab().filter(|t| t.ssh_link().is_some()) {
            self.management.preferred_session = Some(tab.id);
        }
        self.show_tool(TabKind::PortForwards, "端口转发");
        self.management.deleting = None;
        cx.notify();
    }
    fn gateways(&self) -> Vec<Gateway> {
        let mut hosts: Vec<_> = self
            .tabs
            .iter()
            .filter(|t| t.ssh_session().is_some())
            .filter_map(|t| {
                Some(Gateway {
                    profile: t.source_profile.clone()?,
                    session: Some(t.id),
                })
            })
            .collect();
        hosts.sort_by_key(|h| h.session != self.management.preferred_session);
        for saved in self
            .store
            .profiles()
            .iter()
            .filter(|p| p.kind() == ProtocolKind::Ssh)
        {
            if !hosts.iter().any(|h| {
                h.profile.id == saved.id && h.profile.endpoint_summary() == saved.endpoint_summary()
            }) {
                hosts.push(Gateway {
                    profile: saved.clone(),
                    session: None,
                });
            }
        }
        hosts
    }
    fn begin_forward(
        &mut self,
        kind: ForwardKind,
        rule: Option<&ForwardRule>,
        cx: &mut Context<Self>,
    ) {
        if rule.is_some_and(|r| self.management.locked(r.id)) {
            return;
        }
        let gateway = self
            .gateways()
            .into_iter()
            .find(|host| rule.is_none_or(|r| host.matches(r)));
        self.management.error = None;
        self.management.deleting = None;
        self.management.draft = Some(Draft {
            id: rule.map(|r| r.id),
            kind,
            name: rule.map_or_else(String::new, |r| r.name.clone()),
            gateway,
            choosing: false,
            bind_host: rule.map_or_else(|| "127.0.0.1".into(), |r| r.bind_host.clone()),
            bind_port: rule.map_or_else(String::new, |r| r.bind_port.to_string()),
            target_host: rule
                .filter(|r| !r.target_host.is_empty())
                .map_or_else(|| "127.0.0.1".into(), |r| r.target_host.clone()),
            target_port: rule
                .filter(|r| r.target_port != 0)
                .map_or_else(String::new, |r| r.target_port.to_string()),
        });
        self.focused_target = FocusedTarget::ForwardName;
        self.sync_text_editor();
        cx.notify();
    }
    fn persist_forwards(&mut self, rules: Vec<ForwardRule>) -> bool {
        let mut next = self.settings.clone();
        next.settings_mut().port_forwards = rules;
        if let Err(e) = next.settings().validate().and_then(|()| next.save()) {
            self.management.error = Some(format!("规则未保存，{e}"));
            return false;
        }
        self.settings = next;
        self.management.error = None;
        true
    }
    fn save_forward(&mut self, start: bool, cx: &mut Context<Self>) {
        let Some(draft) = &self.management.draft else {
            return;
        };
        let mut rules = self.settings.settings().port_forwards.clone();
        let id = draft.id.unwrap_or_else(|| {
            rules
                .iter()
                .map(|r| r.id)
                .max()
                .unwrap_or(0)
                .saturating_add(1)
        });
        if self.management.locked(id) {
            return;
        }
        let chosen = draft.gateway.as_ref().and_then(|h| h.session);
        let rule = match draft.rule(id) {
            Ok(r) => r,
            Err(e) => {
                self.management.error = Some(e);
                cx.notify();
                return;
            }
        };
        if rules.iter().any(|r| {
            r.id != rule.id
                && r.profile_id == rule.profile_id
                && r.ssh_endpoint == rule.ssh_endpoint
                && r.kind == rule.kind
                && r.specification().ok() == rule.specification().ok()
        }) {
            self.management.error = Some("这条转发规则已经存在".into());
            cx.notify();
            return;
        }
        if let Some(slot) = rules.iter_mut().find(|r| r.id == id) {
            *slot = rule.clone();
        } else {
            rules.push(rule.clone());
        }
        if self.persist_forwards(rules) {
            self.management.draft = None;
            self.focused_target = FocusedTarget::None;
            if let Some(tab) = chosen {
                self.management.preferred_session = Some(tab);
            }
            if start {
                self.toggle_forward(rule, cx);
            }
        }
        cx.notify();
    }
    fn delete_forward(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.management.locked(id) {
            return;
        }
        if self.management.deleting != Some(id) {
            self.management.deleting = Some(id);
        } else {
            let mut rules = self.settings.settings().port_forwards.clone();
            rules.retain(|r| r.id != id);
            if self.persist_forwards(rules) {
                self.management.deleting = None;
            }
        }
        cx.notify();
    }

    pub fn forwarding_active(&self, id: u64) -> bool {
        self.management
            .running
            .get(&id)
            .is_some_and(|run| run.attached(&self.tabs))
    }
    fn toggle_forward(&mut self, rule: ForwardRule, cx: &mut Context<Self>) {
        let id = rule.id;
        if self.management.busy.contains(&id) {
            return;
        }
        self.management.error = None;
        self.management.deleting = None;
        if self.management.waiting.remove(&id).is_some() {
            cx.notify();
            return;
        }
        if let Some(run) = self.management.running.get(&id) {
            self.execute_forward(run.clone(), false, cx);
            return;
        }
        let Some(host) = self.gateways().into_iter().find(|h| h.matches(&rule)) else {
            self.management.error = Some("关联的 SSH 主机已变更，请编辑规则重新选择".into());
            cx.notify();
            return;
        };
        if let Some(tab) = host.session
            && let Some(link) = self
                .tabs
                .iter()
                .find(|t| t.id == tab)
                .and_then(WorkspaceTab::ssh_transport)
                .filter(|s| s.session().is_some())
                .cloned()
        {
            self.execute_forward(Running { tab, link, rule }, true, cx);
        } else {
            // Only a deliberate “连接并启动” click queues an offline rule.
            let previous = self.active_tab().map(|t| t.id);
            self.open_embedded_profile(host.profile);
            if let Some(tab) = self
                .active_tab()
                .filter(|t| Some(t.id) != previous && t.ssh_link().is_some())
            {
                self.management.waiting.insert(id, tab.id);
            } else {
                self.management.error = Some(self.status_message.clone());
            }
        }
        cx.notify();
    }
    fn execute_forward(&mut self, run: Running, start: bool, cx: &mut Context<Self>) {
        let id = run.rule.id;
        if !self.management.busy.insert(id) {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (run, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = match run.link.session() {
                        Some(login_ref) => {
                            rift_desktop::change_forward(login_ref, &run.rule, start)
                        }
                        None if !start => Ok(()),
                        None => Err("SSH 会话已断开，转发未启动".into()),
                    };
                    (run, result)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.management.busy.remove(&id);
                match result {
                    // Closing the terminal during a start must undo the listener
                    // even if an SFTP channel is keeping the master online.
                    Ok(()) if start && !run.attached(&app.tabs) => {
                        app.execute_forward(run, false, cx);
                    }
                    Ok(()) if start => {
                        app.management.running.insert(id, run);
                    }
                    Ok(()) => {
                        app.management.running.remove(&id);
                    }
                    Err(e) => {
                        if !run.attached(&app.tabs) {
                            app.management.running.remove(&id);
                        }
                        app.management.error = Some(e);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn sync_management(&mut self, cx: &mut Context<Self>) {
        self.sync_personal_login(cx);
        self.sync_credential_visibility();
        // A terminal owns its forwards, not the entire transport. Cancel
        // each rule on the exact original login_ref before releasing the link.
        let stopped: Vec<_> = self
            .management
            .running
            .values()
            .filter(|run| !self.management.busy.contains(&run.rule.id) && !run.attached(&self.tabs))
            .cloned()
            .collect();
        for run in stopped {
            self.execute_forward(run, false, cx);
        }
        for (id, source) in std::mem::take(&mut self.management.waiting) {
            let Some(tab) = self
                .tabs
                .iter()
                .find(|t| t.id == source && t.ssh_link().is_some())
            else {
                self.management.error = Some("SSH 登录未完成，转发未启动".into());
                continue;
            };
            let Some(link) = tab
                .ssh_transport()
                .filter(|link| link.session().is_some())
                .cloned()
            else {
                self.management.waiting.insert(id, source);
                continue;
            };
            if let Some(rule) = self
                .settings
                .settings()
                .port_forwards
                .iter()
                .find(|r| r.id == id)
                .cloned()
            {
                if self.active_tab().is_some_and(|t| t.id == source)
                    && let Some(index) = self
                        .tabs
                        .iter()
                        .position(|t| matches!(t.kind, TabKind::PortForwards))
                {
                    self.select_tab(index);
                }
                self.execute_forward(
                    Running {
                        tab: source,
                        link,
                        rule,
                    },
                    true,
                    cx,
                );
            }
        }
        self.clear_old_credentials(cx);
    }
    pub(super) fn handle_management_key(
        &mut self,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.show_new_profile_modal {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if !matches!(
            self.active_tab().map(|t| &t.kind),
            Some(TabKind::PortForwards)
        ) {
            return false;
        }
        if key == "escape" {
            if let Some(draft) = self.management.draft.as_mut()
                && draft.choosing
            {
                draft.choosing = false;
                return true;
            }
            self.management.draft = None;
            self.management.error = None;
            self.management.deleting = None;
            self.focused_target = FocusedTarget::None;
            return true;
        }
        let Some(draft) = &self.management.draft else {
            return false;
        };
        if !matches!(
            self.focused_target,
            FocusedTarget::ForwardName
                | FocusedTarget::BindHost
                | FocusedTarget::BindPort
                | FocusedTarget::TargetHost
                | FocusedTarget::TargetPort
        ) {
            return false;
        }
        match key {
            "tab" => {
                let fields = [
                    FocusedTarget::ForwardName,
                    FocusedTarget::BindHost,
                    FocusedTarget::BindPort,
                    FocusedTarget::TargetHost,
                    FocusedTarget::TargetPort,
                ];
                let n = if draft.kind == ForwardKind::Dynamic {
                    3
                } else {
                    5
                };
                let index = fields
                    .iter()
                    .position(|&f| f == self.focused_target)
                    .unwrap_or(0);
                self.focused_target = fields[(index
                    + if event.keystroke.modifiers.shift {
                        n - 1
                    } else {
                        1
                    })
                    % n];
                self.sync_text_editor();
                true
            }
            "enter" => {
                self.save_forward(false, cx);
                true
            }
            _ => false,
        }
    }
}

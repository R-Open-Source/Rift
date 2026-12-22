use super::*;

/// A file location may share a terminal's authenticated control socket or
/// own the SFTP subsystem directly. Neither path changes the active tab.
pub(super) struct Mount {
    pub(super) destination: u64,
    source: Source,
    pub(super) side: Side,
    generation: u64,
}

enum Source {
    Terminal(u64),
    #[cfg(unix)]
    Files(Box<FileConnection>),
}

#[cfg(unix)]
pub(super) struct FileConnection {
    pub(super) link: Arc<rtermx_desktop::SshLink>,
    profile: ConnectionProfile,
    process: rtermx_protocols::PendingSftp,
}

#[cfg(unix)]
impl FileConnection {
    pub(super) fn finish(self) -> Result<FilePane, ProtocolError> {
        let socket = self
            .link
            .socket()
            .ok_or_else(|| ProtocolError::Io("SFTP 连接已断开".into()))?;
        let config = sftp_config(&self.profile, true)
            .ok_or_else(|| ProtocolError::InvalidConfig("请选择 SSH 主机".into()))?;
        let fs = self.process.finish(config, socket.to_owned())?;
        let mut pane = FilePane::new(Arc::from(fs), Some(self.profile));
        pane.file_link = Some(self.link);
        Ok(pane)
    }
}

fn sftp_config(profile: &ConnectionProfile, authenticated: bool) -> Option<SftpConfig> {
    let ConnectionConfig::Ssh(ssh) = &profile.config else {
        return None;
    };
    Some(SftpConfig {
        host: ssh.host.clone(),
        port: ssh.port,
        username: ssh.username.clone(),
        auth: if authenticated {
            Default::default()
        } else {
            ssh.auth.clone()
        },
        remote_path: ".".into(),
    })
}

pub(super) fn file_profile(src: &WorkspaceTab) -> Option<ConnectionProfile> {
    let mut profile = src.source_profile.clone()?;
    profile.config = ConnectionConfig::Sftp(sftp_config(&profile, src.ssh_socket().is_some())?);
    Some(profile)
}

#[cfg(unix)]
pub(super) fn shared_pane(
    link: Arc<rtermx_desktop::SshLink>,
    profile: &ConnectionProfile,
) -> Result<FilePane, ProtocolError> {
    let socket = link
        .socket()
        .ok_or_else(|| ProtocolError::Io("SSH 连接已断开".into()))?;
    let auth = SessionAuth {
        ssh_control: Some(socket.to_owned()),
        ..Default::default()
    };
    let fs = rtermx_protocols::open_storage(profile, &auth)?;
    let mut pane = FilePane::new(Arc::from(fs), Some(profile.clone()));
    pane.ssh_socket = auth.ssh_control;
    pane.file_link = Some(link);
    Ok(pane)
}

/// Remote edits can use a surviving file channel even after its shell exits.
/// Match the original login, never another connection to the same address.
pub(super) fn socket_online(tabs: &[WorkspaceTab], socket: &std::path::Path) -> bool {
    tabs.iter().any(|tab| {
        if tab.ssh_socket() == Some(socket) {
            return true;
        }
        #[cfg(unix)]
        if let Some(files) = tab.files() {
            return files.panes.iter().any(|pane| {
                !pane.choose_server
                    && pane.ssh_socket.as_deref() == Some(socket)
                    && pane.file_link.as_ref().and_then(|link| link.socket()) == Some(socket)
            });
        }
        false
    })
}

impl RtermxApp {
    pub(super) fn choose_ssh_files(
        &mut self,
        destination: u64,
        side: Side,
        profile: ConnectionProfile,
        cx: &mut Context<Self>,
    ) {
        if let Some(source) = self.tabs.iter().find(|t| {
            t.ssh_socket().is_some()
                && t.source_profile
                    .as_ref()
                    .is_some_and(|p| p.config == profile.config)
        }) {
            self.mount_ssh(destination, side, source.id, cx);
            return;
        }
        #[cfg(unix)]
        {
            let start = || {
                let link = rtermx_desktop::SshLink::from_store(
                    profile.clone(),
                    &self.store,
                    self.vault.clone(),
                    self.ssh_options.clone(),
                    self.make_wake(),
                )?;
                let process = link.start_sftp()?;
                Ok::<_, String>(FileConnection {
                    link: Arc::new(link),
                    profile,
                    process,
                })
            };
            match start() {
                Ok(login) => {
                    self.wait_for_mount(destination, side, Source::Files(Box::new(login)), cx)
                }
                Err(error) => {
                    if let Some(pane) = self.file_pane_mut(side) {
                        pane.last_error = Some(error);
                    }
                    cx.notify();
                }
            }
        }
        #[cfg(not(unix))]
        {
            // The native SFTP client cannot traverse OpenSSH jump chains.
            // Never silently dial the destination directly.
            if let ConnectionConfig::Ssh(cfg) = &profile.config
                && (cfg.jump_host.is_some() || cfg.jump_profile_id.is_some())
            {
                if let Some(pane) = self.file_pane_mut(side) {
                    pane.last_error = Some("当前平台的文件传输暂不支持 SSH 跳板机".into());
                }
                cx.notify();
                return;
            }
            let Some(config) = sftp_config(&profile, false) else {
                return;
            };
            let mut profile = profile;
            profile.config = ConnectionConfig::Sftp(config);
            self.connect_files(destination, Some(side), profile, SessionAuth::default(), cx);
        }
    }

    pub(super) fn mount_ssh(
        &mut self,
        destination: u64,
        side: Side,
        source: u64,
        cx: &mut Context<Self>,
    ) {
        self.wait_for_mount(destination, side, Source::Terminal(source), cx);
    }

    fn wait_for_mount(
        &mut self,
        destination: u64,
        side: Side,
        source: Source,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == destination) else {
            return;
        };
        let Some(browser) = tab.files_mut() else {
            return;
        };
        let pane = &mut browser.panes[side];
        pane.generation += 1;
        let generation = pane.generation;
        pane.loading = Some("正在连接 SFTP…".into());
        pane.last_error = None;
        self.file_ui
            .waiting
            .retain(|m| m.destination != destination || m.side != side);
        #[cfg(unix)]
        if matches!(source, Source::Files(_)) {
            // Askpass wakes the UI on prompts and success. A refused connection
            // produces neither, and this process has no terminal output pump.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    if !this
                        .update(cx, |app, cx| {
                            let Some(mount) = app.file_ui.waiting.iter_mut().find(|m| {
                                m.destination == destination
                                    && m.side == side
                                    && m.generation == generation
                            }) else {
                                return false;
                            };
                            let Source::Files(login) = &mut mount.source else {
                                return false;
                            };
                            if login.process.exited() || login.link.socket().is_some() {
                                cx.notify();
                                return false;
                            }
                            true
                        })
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        self.file_ui.waiting.push(Mount {
            destination,
            side,
            source,
            generation,
        });
        self.resume_mounts(cx);
        cx.notify();
    }

    pub(super) fn pending_file_login(&self, side: Side) -> bool {
        self.active_tab().is_some_and(|tab| {
            self.file_ui
                .waiting
                .iter()
                .any(|m| m.destination == tab.id && m.side == side)
        })
    }

    pub(super) fn cancel_file_login(&mut self, side: Side) {
        let Some(id) = self.active_tab().map(|t| t.id) else {
            return;
        };
        self.file_ui
            .waiting
            .retain(|m| m.destination != id || m.side != side);
        if self
            .file_ui
            .pending_send
            .as_ref()
            .is_some_and(|p| p.target == id && p.side == side)
        {
            self.file_ui.pending_send = None;
        }
        if let Some(pane) = self.file_pane_mut(side) {
            pane.loading = None;
        }
    }

    fn resume_mounts(&mut self, cx: &mut Context<Self>) {
        for m in std::mem::take(&mut self.file_ui.waiting) {
            #[cfg(unix)]
            let mut m = m;
            let Some(dest) = self.tabs.iter().position(|t| t.id == m.destination) else {
                continue;
            };
            if !self.tabs[dest]
                .files()
                .is_some_and(|b| b.panes[m.side].generation == m.generation)
            {
                continue;
            }
            #[cfg(unix)]
            if let Source::Files(login) = &mut m.source {
                if login.process.exited() {
                    if self
                        .file_ui
                        .auth
                        .get(&m.destination)
                        .is_some_and(|a| a.side == Some(m.side) && a.ssh.is_some())
                    {
                        self.file_ui.auth.remove(&m.destination);
                        if self.active_tab == Some(dest) {
                            self.restore_workspace_focus();
                        }
                    }
                    let pane = &mut self.tabs[dest].files_mut().unwrap().panes[m.side];
                    pane.loading = None;
                    pane.last_error =
                        Some("SFTP 连接失败，请检查 SSH 地址、主机指纹和登录凭据".into());
                    continue;
                }
                if login.link.socket().is_none() {
                    self.file_ui.waiting.push(m);
                    continue;
                }
            }
            match m.source {
                #[cfg(unix)]
                Source::Files(login) => {
                    self.connect_files_using(
                        m.destination,
                        Some(m.side),
                        login.profile.clone(),
                        FileLogin::Subsystem(login),
                        cx,
                    );
                }
                Source::Terminal(source) => {
                    let Some((src, link)) = self
                        .tabs
                        .iter()
                        .find(|t| t.id == source)
                        .and_then(|t| Some((t, t.ssh_transport()?)))
                    else {
                        let pane = &mut self.tabs[dest].files_mut().unwrap().panes[m.side];
                        pane.loading = None;
                        pane.last_error = Some("SSH 登录未完成或会话已关闭，请重新连接".into());
                        continue;
                    };
                    if cfg!(unix) && link.socket().is_none() {
                        self.file_ui.waiting.push(m);
                        continue;
                    }
                    let Some(p) = file_profile(src) else { continue };
                    #[cfg(unix)]
                    let login = FileLogin::Shared(link.clone());
                    #[cfg(not(unix))]
                    let login = FileLogin::Storage(SessionAuth::default(), true);
                    self.connect_files_using(m.destination, Some(m.side), p, login, cx);
                }
            }
        }
    }

    pub(in crate::app) fn process_ssh_events(&mut self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            let TabKind::LocalTerminal {
                ssh: Some(link),
                session,
                ..
            } = &tab.kind
            else {
                continue;
            };
            if !session.is_alive() {
                link.ended();
                if self
                    .file_ui
                    .auth
                    .get(&tab.id)
                    .is_some_and(|a| a.ssh.is_some() && a.side.is_none())
                {
                    self.file_ui.auth.remove(&tab.id);
                }
                continue;
            }
            if let Some(warning) = link.take_warning() {
                self.file_ui.ssh_warning.insert(tab.id, warning);
            }
        }
        // A closed terminal does not imply a disconnected transport. Retire
        // a pane only if its own authenticated master has actually gone away.
        #[cfg(unix)]
        self.retire_disconnected_panes(cx);
        self.resume_mounts(cx);
        self.show_ssh_challenge();
    }

    #[cfg(unix)]
    fn retire_disconnected_panes(&mut self, cx: &mut Context<Self>) {
        let mut retired = Vec::new();
        for tab in &mut self.tabs {
            let id = tab.id;
            let Some(browser) = tab.files_mut() else {
                continue;
            };
            for (side, pane) in browser.panes.iter_mut().enumerate() {
                if pane.loading.is_some()
                    || !pane
                        .file_link
                        .as_ref()
                        .is_some_and(|link| link.socket().is_none())
                {
                    continue;
                }
                let mut chooser = FilePane::empty();
                chooser.generation = pane.generation + 1;
                chooser.last_error = Some("SFTP 连接已断开，请重新选择主机".into());
                retired.push(std::mem::replace(pane, chooser));
                self.file_ui.scroll.remove(&(id, side));
            }
        }
        if !retired.is_empty() {
            cx.background_executor()
                .spawn(async move { drop(retired) })
                .detach();
        }
    }

    fn show_ssh_challenge(&mut self) {
        if self.show_new_profile_modal || self.file_ui.popup.is_some() {
            return;
        }
        let Some(tab) = self.active_tab() else { return };
        if self.file_ui.auth.contains_key(&tab.id) {
            return;
        }
        let id = tab.id;
        let terminal = || {
            let profile = tab.source_profile.clone()?;
            let prompt = tab.ssh_link()?.take_prompt()?;
            Some((
                prompt,
                profile,
                None,
                self.file_ui.ssh_warning.get(&id).cloned(),
            ))
        };
        #[cfg(unix)]
        let challenge = self
            .file_ui
            .waiting
            .iter()
            .find_map(|mount| {
                if mount.destination != id {
                    return None;
                }
                let Source::Files(login) = &mount.source else {
                    return None;
                };
                Some((
                    login.link.take_prompt()?,
                    login.profile.clone(),
                    Some(mount.side),
                    login.link.take_warning(),
                ))
            })
            .or_else(terminal);
        #[cfg(not(unix))]
        let challenge = terminal();
        let Some((ssh, profile, side, warning)) = challenge else {
            return;
        };
        let profile = ssh.gateway.clone().unwrap_or(profile);
        self.restore_workspace_focus();
        self.focused_target = if ssh.confirm {
            FocusedTarget::None
        } else {
            FocusedTarget::AuthSecret
        };
        let mut auth = SessionAuth::default();
        if ssh.confirm {
            auth.trusted_fingerprint = ssh
                .message
                .split_whitespace()
                .find(|s| s.starts_with("SHA256:") || s.starts_with("MD5:"))
                .map(|s| s.trim_end_matches('.').to_owned())
                .unwrap_or_else(|| ssh.message.clone());
        }
        self.file_ui.error = warning;
        self.file_ui.auth.insert(
            id,
            AuthPrompt {
                side,
                profile,
                auth,
                message: ssh.message.clone(),
                confirm_key: ssh.confirm,
                remember: ssh.can_save,
                vault_unavailable: false,
                ssh: Some(ssh),
            },
        );
        self.sync_text_editor();
    }
}

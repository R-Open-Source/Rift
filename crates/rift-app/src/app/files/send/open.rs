//! Alt / Option-click hands one verified path to the desktop. No text from
//! the terminal is executed as a command or interpreted as an arbitrary URI.
use super::*;

use rift_desktop::remote_edit::WorkingFile;

enum SystemItem {
    Local(PathBuf),
    Remote(WorkingFile, Arc<dyn RemoteFs>),
    Folder(PathBuf, tempfile::TempDir),
}

fn open_error(name: &str, error: ProtocolError) -> String {
    match error {
        ProtocolError::NotFound(detail) => format!("打开失败，找不到「{name}」\n{detail}"),
        _ => format!("打开失败，{error}"),
    }
}

impl Source {
    fn system_item(
        self,
        mut pick: TerminalPick,
        local: bool,
        cancel: &AtomicBool,
    ) -> Result<SystemItem, ProtocolError> {
        if local && let Some(cwd) = pick.pid.and_then(cwd_for_pid) {
            pick.update_directory(Some(&cwd));
        }
        let (fs, files) = self.resolve(pick, cancel)?;
        let item = &files[0];
        if local {
            let path = PathBuf::from(&item.path);
            if fs.protocol() != ProtocolKind::LocalTerminal || !path.is_absolute() {
                return Err(ProtocolError::InvalidConfig(
                    "请核对本地文件的完整路径".into(),
                ));
            }
            return Ok(SystemItem::Local(path));
        }
        if item.kind == FileKind::File {
            let file = WorkingFile::download(&*fs, item, cancel)?;
            return Ok(SystemItem::Remote(file, fs));
        }

        // A remote path must never be handed to the OS as a local path.
        // Stage one complete copy via the already authenticated SFTP channel.
        // A fresh private directory also keeps identical leaf names separate.
        let mut builder = tempfile::Builder::new();
        builder.prefix("rift-open-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let temp = builder
            .tempdir()
            .map_err(|e| ProtocolError::Io(format!("无法创建临时目录，{e}")))?;
        let destination = LocalFs::new(temp.path());
        transfer::copy(
            &*fs,
            item,
            &destination,
            &destination.root_path(),
            cancel,
            |_| {},
        )?;
        Ok(SystemItem::Folder(temp.path().join(&item.name), temp))
    }
}

impl RiftApp {
    pub(in crate::app::files) fn open_terminal_item(
        &mut self,
        mut pick: TerminalPick,
        cx: &mut Context<Self>,
    ) {
        if pick.len() != 1 || !self.active_tab().is_some_and(|t| t.id == pick.tab) {
            return;
        }
        self.cancel_terminal_gesture();
        self.file_ui.picked = None;
        self.terminal_view_state.borrow_mut().clear_selection();
        self.status_message.clear();
        if self
            .active_tab()
            .is_some_and(|t| t.protocol() == ProtocolKind::Ssh)
        {
            // Make the download explicit, especially for directories. OSC 7
            // may suggest a source directory but cannot approve a transfer.
            self.complete_ssh_directory(&mut pick);
            if let Some(login_ref) = self.active_tab().and_then(WorkspaceTab::ssh_session)
                && self.file_ui.edits.reopen_on(
                    login_ref,
                    |fs| pick.path(fs, &pick.items[0]).ok(),
                    cx,
                )
            {
                cx.notify();
                return;
            }
            self.file_ui.popup = Some(Popup::Paths(Box::new(PathDialog {
                pick,
                destination: None,
                picker: None,
            })));
            self.file_ui.error = None;
            self.focused_target = FocusedTarget::SendFrom;
            self.sync_text_editor();
            cx.notify();
            return;
        }
        self.start_system_open(pick, cx);
    }

    pub(super) fn start_system_open(&mut self, pick: TerminalPick, cx: &mut Context<Self>) {
        let Some(tab) = self
            .active_tab()
            .filter(|t| t.id == pick.tab && pick.len() == 1)
        else {
            return;
        };
        let Some(source) = self.send_source(&pick) else {
            self.status_message = "无法打开文件，终端已断开".into();
            cx.notify();
            return;
        };
        let local = tab.protocol() == ProtocolKind::LocalTerminal;
        let id = tab.id;
        let pid = pick.pid;
        let name = pick.items[0].name.clone();
        let login_ref = tab.ssh_session().cloned();
        let profile = ssh::file_profile(tab);
        if let Some(login_ref) = login_ref.as_ref()
            && self
                .file_ui
                .edits
                .reopen_on(login_ref, |fs| pick.path(fs, &pick.items[0]).ok(), cx)
        {
            cx.notify();
            return;
        }
        let request = Arc::new(AtomicBool::new(false));
        self.file_ui.opening = Some(request.clone());
        cx.spawn(async move |this, cx| {
            let cancel = request.clone();
            let result = cx
                .background_executor()
                .spawn(async move { source.system_item(pick, local, &cancel) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if !app
                    .file_ui
                    .opening
                    .as_ref()
                    .is_some_and(|r| Arc::ptr_eq(r, &request))
                {
                    return;
                }
                app.file_ui.opening = None;
                cx.notify();
                let active = app.active_tab().is_some_and(|tab| {
                    tab.id == id
                        && tab.ssh_session() == login_ref.as_ref()
                        && matches!(&tab.kind, TabKind::LocalTerminal { session, .. }
                            if session.is_alive() && session.process_id() == pid)
                });
                if !active
                    || app.focused_target != FocusedTarget::TerminalViewport
                    || app.file_ui.popup.is_some()
                    || app.file_ui.auth.contains_key(&id)
                    || app.show_new_profile_modal
                {
                    return;
                }
                match result {
                    Ok(SystemItem::Local(path)) => cx.open_with_system(&path),
                    Ok(SystemItem::Remote(file, fs)) => {
                        app.watch_edit(file, fs, login_ref, profile, cx)
                    }
                    Ok(SystemItem::Folder(path, temp)) => {
                        app.file_ui.opened_copies.push(temp);
                        cx.open_with_system(&path);
                    }
                    Err(error) => app.status_message = open_error(&name, error),
                }
            });
        })
        .detach();
        cx.notify();
    }
}

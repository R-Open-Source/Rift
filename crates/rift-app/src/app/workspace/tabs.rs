//! The menu targets a stable session id. Opening it never switches sessions.
use super::*;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Duplicate,
    Rename,
    Close,
}

impl RiftApp {
    pub(super) fn session_action(
        &mut self,
        id: u64,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_workspace_focus();
        window.focus(&self.focus_handle, cx);
        cx.notify();
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let TabKind::LocalTerminal { session, ssh, .. } = &self.tabs[index].kind else {
            return;
        };
        match action {
            Action::Rename => {
                self.select_tab(index);
                self.start_tab_rename();
            }
            Action::Close => self.close_tab_async(index, cx),
            // A shared terminal is a view of a peer's process. It cannot be
            // forked here, and must never silently turn into a local shell.
            Action::Duplicate if session.remote().is_some() => {}
            Action::Duplicate => {
                if ssh.is_none()
                    && session.is_alive()
                    && let Some(pid) = session.process_id()
                {
                    cx.spawn(async move |this, cx| {
                        let cwd = cx.background_executor().spawn(async move {
                            files::cwd_for_pid(pid).map(PathBuf::from).filter(|p| p.is_dir())
                        }).await;
                        let _ = this.update(cx, |app, cx| {
                            if app.tabs.iter().find(|t| t.id == id).is_some_and(|t| {
                                matches!(&t.kind, TabKind::LocalTerminal { session, .. } if session.process_id() == Some(pid))
                            }) {
                                app.duplicate_terminal(id, cwd, cx);
                            }
                        });
                    }).detach();
                } else {
                    self.duplicate_terminal(id, None, cx);
                }
            }
        }
    }

    fn duplicate_terminal(&mut self, id: u64, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let next = self.alloc_tab_id();
        let source = &self.tabs[index];
        let TabKind::LocalTerminal { config, ssh, .. } = &source.kind else {
            return;
        };
        let mut config = config.clone();
        if let Some(path) = cwd {
            config.working_dir = Some(path);
        }
        let link = ssh
            .as_ref()
            .map(|s| s.restart(self.make_wake()).map(Arc::new))
            .transpose();
        // Copy launch settings, never live PTYs, pending input, forwarded ports
        // or file panels. OpenSSH retains the original route and vault scope.
        match link.and_then(|link| {
            WorkspaceTab::open_shell(
                next,
                source.title.clone(),
                config,
                Some(self.make_wake()),
                link,
                self.initial_terminal_size(),
            )
        }) {
            Ok(mut tab) => {
                tab.alias.clone_from(&source.alias);
                tab.source_profile.clone_from(&source.source_profile);
                if let Some(profile) = &tab.source_profile {
                    self.remember_profile(profile);
                }
                self.tabs.insert(index + 1, tab);
                self.ui.return_tabs.insert(next, id);
                self.select_tab(index + 1);
            }
            Err(e) => self.status_message = format!("复制会话失败，{e}"),
        }
        cx.notify();
    }
}

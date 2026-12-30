//! UI-facing operations. Blocking filesystem and network work runs on GPUI's
//! background executor. Results are applied by tab ID and generation, never by selection.

use super::*;
use rift_core::SessionAuth;

impl RiftApp {
    pub fn close_tab_async(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(tab) = self.remove_tab(index) {
            // Shutting down a transport may wait for the remote end.
            cx.background_executor()
                .spawn(async move {
                    drop(tab);
                })
                .detach();
            cx.notify();
        }
    }

    pub fn open_saved_profile_async(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(profile) = self.store.get(id).cloned() {
            self.open_profile_async(profile, cx);
        } else {
            self.status_message = "未找到指定的连接，请在连接中心中选择".into();
            cx.notify();
        }
    }

    pub fn open_profile_async(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        if !profile.kind().supports_filesystem() {
            self.open_profile(profile);
            cx.notify();
            return;
        }
        if let Err(err) = profile.validate() {
            self.status_message = format!("连接配置无效：{err}");
            cx.notify();
            return;
        }
        if self.reuse_storage_tab(&profile) {
            let tab = self.active_tab().unwrap();
            let files = tab.files().unwrap();
            if !files.current().choose_server {
                self.remember_profile(&profile);
            } else if files.active == RIGHT && self.can_retry_storage(tab.id) {
                self.connect_remote_tab_async(tab.id, cx);
            }
            cx.notify();
            return;
        }
        let (id, retired) = self.storage_destination(profile);
        if let Some(retired) = retired {
            cx.background_executor()
                .spawn(async move { drop(retired) })
                .detach();
        }
        self.connect_remote_tab_async(id, cx);
    }

    pub fn open_local_files_tab_async(&mut self, fs: LocalFs, cx: &mut Context<Self>) {
        if let Some(index) = self.transfer_index() {
            self.select_tab(index);
            self.switch_transfer_local(fs, cx);
            return;
        }
        let id = self.alloc_tab_id();
        let path = fs.root_path();
        self.tabs.push(WorkspaceTab::file_tab(
            id,
            "文件传输".into(),
            FileBrowser::local(fs),
        ));
        self.active_tab = Some(self.tabs.len() - 1);
        self.reconcile_focus_for_active_tab();
        self.navigate_file_pane(id, LEFT, path, Navigation::Refresh, cx);
    }

    pub fn retry_active_remote_profile_async(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.active_tab().map(|tab| tab.id) {
            self.connect_remote_tab_async(id, cx);
        }
    }

    fn connect_remote_tab_async(&mut self, id: u64, cx: &mut Context<Self>) {
        if !self.can_retry_storage(id) {
            return;
        }
        if let Some(tab) = self.tabs.iter().find(|t| t.id == id)
            && let TabKind::RemoteProfile { profile, .. } = &tab.kind
        {
            self.connect_files(id, None, profile.clone(), SessionAuth::default(), cx);
        }
    }

    pub fn run_active_probe_async(&mut self, cx: &mut Context<Self>) {
        if self.active_tab().is_some_and(|tab| tab.loading.is_some()) {
            self.status_message = "当前连接操作尚未完成，请稍候再检测".into();
            cx.notify();
            return;
        }
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let profile = match &tab.kind {
            TabKind::RemoteProfile { profile, .. } => profile.clone(),
            _ => match &tab.source_profile {
                Some(profile) => profile.clone(),
                None => return,
            },
        };
        let id = tab.id;
        tab.operation_id += 1;
        let generation = tab.operation_id;
        tab.loading = Some("正在检测连接…".into());
        cx.spawn(async move |this, cx| {
            let result =
                cx.background_executor()
                    .spawn(async move {
                        rift_protocols::probe_connection(&profile, Duration::from_secs(2))
                    })
                    .await;
            let _ = this.update(cx, |app, cx| {
                let Some(tab) = app
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.id == id && tab.operation_id == generation)
                else {
                    return;
                };
                tab.loading = None;
                match result {
                    Ok(report) => {
                        app.status_message = report.detail.clone();
                        if let TabKind::RemoteProfile {
                            probe_report,
                            last_error,
                            ..
                        } = &mut tab.kind
                        {
                            *probe_report = Some(Box::new(report));
                            *last_error = None;
                        }
                    }
                    Err(error) => {
                        app.status_message = format!("检测失败：{error}");
                        if let TabKind::RemoteProfile {
                            probe_report,
                            last_error,
                            ..
                        } = &mut tab.kind
                        {
                            *probe_report = None;
                            *last_error = Some(error.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

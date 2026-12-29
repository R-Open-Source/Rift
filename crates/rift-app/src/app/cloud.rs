//! User-controlled pairing, sharing and profile sync. The local IPC access
//! switch is independent. All network and system vault I/O stays off GPUI.
pub(super) mod view;
use super::*;
use rift_desktop::LoginKey;
use rift_link::{
    DeviceKey, EndpointId, Invite, Link,
    sync::{Prefer, Review, SyncResult},
};
use std::sync::OnceLock;
use tokio::runtime::Runtime;
use zeroize::{Zeroize, Zeroizing};

pub(super) fn network() -> Result<&'static Runtime, String> {
    static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("rift-devices")
                .build()
        })
        .as_ref()
        .map_err(|_| "无法启动设备网络服务".into())
}

#[derive(Clone, Copy)]
enum Confirm {
    Allow(u64),
    Remove(EndpointId),
    Forget,
}

pub(super) struct Devices {
    pub(super) name: String,
    pub(super) code: Zeroizing<String>,
    link: Option<Arc<Link>>,
    busy: bool,
    note: String,
    failed: bool,
    unsaved: Option<DeviceKey>,
    confirm: Option<Confirm>,
    review: Option<Review>,
    timer: Option<gpui::Task<()>>,
}
impl Devices {
    pub(super) fn blocks_restart(&self) -> bool {
        self.busy || self.unsaved.is_some() || self.review.is_some()
    }
}

impl Default for Devices {
    fn default() -> Self {
        let name = if cfg!(target_os = "macos") {
            "我的 Mac"
        } else if cfg!(windows) {
            "Windows 电脑"
        } else {
            "Linux 电脑"
        };
        Self {
            name: name.into(),
            code: Zeroizing::default(),
            link: None,
            busy: false,
            note: String::new(),
            failed: false,
            unsaved: None,
            confirm: None,
            review: None,
            timer: None,
        }
    }
}

impl RiftApp {
    fn device_task<T: Send + 'static>(
        &mut self,
        progress: &str,
        cx: &mut Context<Self>,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
        finish: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        if self.devices.busy {
            return;
        }
        let Ok(rt) = network() else {
            self.device_note("无法启动设备网络服务", true, cx);
            return;
        };
        self.devices.busy = true;
        self.device_note(progress, false, cx);
        let task = rt.spawn(work);
        cx.spawn(async move |this, cx| {
            // Keep GPUI's window scheduler on its own thread. Tokio callbacks
            // only wake the existing PTY dirty flag, never a UI future.
            while !task.is_finished() {
                cx.background_executor()
                    .timer(Duration::from_millis(25))
                    .await;
            }
            let result = task.await.unwrap_or_else(|_| Err("设备服务已停止".into()));
            let _ = this.update(cx, move |app, cx| {
                app.devices.busy = false;
                app.devices.note.clear();
                match result {
                    Ok(value) => finish(app, value, cx),
                    Err(msg) => app.device_note(msg, true, cx),
                }
                cx.notify()
            });
        })
        .detach();
    }

    fn device_note(&mut self, message: impl Into<String>, failed: bool, cx: &mut Context<Self>) {
        self.devices.note = message.into();
        self.devices.failed = failed;
        cx.notify();
    }

    pub(super) fn restore_device(&mut self, cx: &mut Context<Self>) {
        if self.devices.busy || self.devices.link.is_some() {
            return;
        }
        if let Some(key) = self.devices.unsaved.clone() {
            self.activate_identity(key, cx);
            return;
        }
        if !self.settings.settings().device_paired {
            return;
        }
        let vault = self.vault.clone();
        let wake = self.make_wake();
        self.device_task(
            "正在连接设备…",
            cx,
            async move {
                let Some(data) = tokio::task::spawn_blocking(move || {
                    vault.read_password(&LoginKey::paired_device())
                })
                .await
                .map_err(|_| "无法读取设备密钥")??
                else {
                    return Ok(None);
                };
                let identity = DeviceKey::load(&data).map_err(|e| e.to_string())?;
                Link::start(identity, false, wake)
                    .await
                    .map(Some)
                    .map_err(|e| e.to_string())
            },
            |app, link, cx| match link {
                Some(link) => app.use_link(link, cx),
                None => {
                    // Only reset pairing for an absent key. A locked vault
                    // must remain retryable without losing its settings.
                    app.clear_device_settings();
                    app.device_note("未找到设备密钥，请重新配对", true, cx);
                }
            },
        )
    }

    pub(super) fn pair_device(&mut self, cx: &mut Context<Self>) {
        if self.devices.link.is_some()
            || self.devices.busy
            || self.devices.unsaved.is_some()
            || self.settings.settings().device_paired
        {
            return;
        }
        let name = self.devices.name.trim().to_owned();
        if let Err(e) = Invite::parse(&self.devices.code) {
            self.device_note(e.to_string(), true, cx);
            return;
        }
        let code = std::mem::take(&mut self.devices.code);
        self.set_focused_target(FocusedTarget::None);
        self.text_editor.clear_secret();
        self.device_task(
            "正在验证配对码…",
            cx,
            async move {
                DeviceKey::pair(&code, &name)
                    .await
                    .map_err(|e| e.to_string())
            },
            Self::activate_identity,
        );
    }

    fn activate_identity(&mut self, key: DeviceKey, cx: &mut Context<Self>) {
        // Enrollment is single-use. Keep a retryable identity even when the
        // vault or endpoint fails after a successful enrollment.
        self.devices.unsaved = Some(key.clone());
        let vault = self.vault.clone();
        let wake = self.make_wake();
        self.device_task(
            "正在保存设备密钥…",
            cx,
            async move {
                let saved = save_identity(vault, key.clone()).await;
                Ok((Link::start(key, false, wake).await, saved))
            },
            |app, (link, saved), cx| {
                app.device_saved(saved, cx);
                match link {
                    Ok(link) => app.use_link(link, cx),
                    Err(_) if app.devices.unsaved.is_none() => {
                        app.device_note("已完成配对，连接未启动，请重新连接", true, cx)
                    }
                    Err(_) => {}
                }
            },
        );
    }

    fn clear_device_settings(&mut self) {
        let settings = self.settings.settings_mut();
        settings.device_paired = false;
        settings.device_paused = false;
        settings.sync_connections = false;
        self.persist_settings();
        self.devices = Default::default();
    }

    fn device_saved(&mut self, saved: Result<(), String>, cx: &mut Context<Self>) {
        if let Err(e) = saved {
            self.device_note(format!("密钥尚未保存，请在退出前重试。{e}"), true, cx);
        } else {
            self.devices.unsaved = None;
            self.settings.settings_mut().device_paired = true;
            self.settings.settings_mut().device_paused = false;
            self.persist_settings();
            self.device_note("已配对，本机终端默认不共享", false, cx);
        }
    }
    fn retry_device_save(&mut self, cx: &mut Context<Self>) {
        if let Some(link) = &self.devices.link {
            let key = link.device().clone();
            let vault = self.vault.clone();
            self.device_task(
                "正在保存…",
                cx,
                async move { Ok(save_identity(vault, key).await) },
                Self::device_saved,
            );
        }
    }
    fn use_link(&mut self, link: Arc<Link>, cx: &mut Context<Self>) {
        self.devices.name.clone_from(&link.device().name);
        self.devices.link = Some(link);
        if self.settings.settings().device_paused {
            self.settings.settings_mut().device_paused = false;
            self.persist_settings();
        }
        self.devices.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(8)).await;
                if this
                    .update(cx, |app, cx| {
                        if app.settings.settings().sync_connections
                            && app.devices.review.is_none()
                            && !app.devices.busy
                            && !app.show_new_profile_modal
                            && app.devices.link.as_ref().is_some_and(|l| {
                                l.directory().connected && l.needs_sync(&app.store)
                            })
                        {
                            app.sync_devices(None, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn invite_device(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.devices.link.clone() else {
            return;
        };
        self.device_task(
            "生成配对码…",
            cx,
            async move { link.invite().await.map_err(|e| e.to_string()) },
            |app, code, cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(code.to_string()));
                app.device_note(
                    "配对码已复制，10 分钟内在另一台 Rift 粘贴。仅可使用一次。",
                    false,
                    cx,
                );
            },
        );
    }

    fn sync_devices(&mut self, choice: Option<Prefer>, cx: &mut Context<Self>) {
        #[cfg(feature = "online")]
        if self.reign.library_busy() {
            return;
        }
        if self.devices.busy || self.show_new_profile_modal {
            return;
        }
        let Some(link) = self.devices.link.clone() else {
            return;
        };
        let resolution = self.devices.review.take().zip(choice);
        let source = self.store.clone();
        self.device_task(
            "正在同步连接库…",
            cx,
            async move {
                let result = link
                    .sync(&source, resolution)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok((source, result))
            },
            |app, (source, result), cx| {
                if app.store.profiles() != source.profiles()
                    || app.store.groups() != source.groups()
                    || app.show_new_profile_modal
                {
                    app.device_note("本机连接有新改动，已保留。请重新同步。", true, cx);
                    return;
                }
                match result {
                    SyncResult::Review(review) => app.devices.review = Some(review),
                    SyncResult::Applied {
                        library,
                        revision,
                        uploaded,
                        changed,
                    } => {
                        if let Err(e) = library.save() {
                            app.device_note(format!("保存连接库失败，{e}"), true, cx);
                            return;
                        }
                        app.store = library;
                        if app.prune_system_hints() {
                            app.persist_settings();
                        }
                        app.reset_library_cursor();
                        let message = if uploaded || changed != 0 {
                            format!("同步完成 · 版本 {revision} · 本机更新 {changed} 项")
                        } else {
                            "连接库已是最新".into()
                        };
                        app.device_note(message, false, cx);
                    }
                }
            },
        );
    }

    fn toggle_sync(&mut self, cx: &mut Context<Self>) {
        let yes = !self.settings.settings().sync_connections;
        #[cfg(feature = "online")]
        if yes && self.reign.library_busy() {
            self.device_note("请先完成 Reign 同步操作", true, cx);
            return;
        }
        self.settings.settings_mut().sync_connections = yes;
        self.persist_settings();
        if yes {
            self.sync_devices(None, cx)
        }
        cx.notify();
    }

    pub(super) fn cancel_device_action(&mut self) {
        self.devices.code.zeroize();
        self.devices.confirm = None;
    }

    fn disconnect_device(&mut self, cx: &mut Context<Self>) {
        self.devices.timer = None;
        self.devices.review = None;
        self.cancel_device_action();
        for tab in &mut self.tabs {
            if let TabKind::LocalTerminal { session, .. } = &mut tab.kind {
                session.unpublish();
                if let Some(remote) = session.remote() {
                    let _ = remote.close();
                }
            }
        }
        if let Some(link) = self.devices.link.take() {
            link.close()
        }
        self.settings.settings_mut().device_paused = true;
        self.persist_settings();
        self.device_note("已暂停连接和共享", false, cx);
    }

    fn confirm_device_action(&mut self, cx: &mut Context<Self>) {
        if self.devices.busy {
            return;
        }
        match self.devices.confirm.take() {
            Some(Confirm::Allow(id)) => self.set_share(id, Some(true), cx),
            Some(Confirm::Remove(id)) => {
                let Some(link) = self.devices.link.clone() else {
                    return;
                };
                self.device_task(
                    "正在移除设备…",
                    cx,
                    async move { link.revoke(id).await.map_err(|e| e.to_string()) },
                    |app, _, cx| app.device_note("设备已移除", false, cx),
                );
            }
            Some(Confirm::Forget) => {
                let vault = self.vault.clone();
                let link = self.devices.link.clone();
                self.device_task(
                    "正在解除配对…",
                    cx,
                    async move {
                        if let Some(link) = link
                            && !link.device().owner
                            && link.directory().connected
                        {
                            link.revoke(link.device().id())
                                .await
                                .map_err(|e| e.to_string())?;
                        }
                        tokio::task::spawn_blocking(move || {
                            vault.forget(&LoginKey::paired_device())
                        })
                        .await
                        .map_err(|_| "无法删除本机密钥")??;
                        Ok(())
                    },
                    |app, (), cx| {
                        app.disconnect_device(cx);
                        app.clear_device_settings();
                    },
                );
            }
            None => {}
        }
    }

    pub(super) fn set_share(&mut self, id: u64, writable: Option<bool>, cx: &mut Context<Self>) {
        self.devices.confirm = None;
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        let title = tab.display_title();
        let authenticated = tab.protocol() != ProtocolKind::Ssh || tab.ssh_session().is_some();
        let TabKind::LocalTerminal { session, .. } = &mut tab.kind else {
            return;
        };
        if let Some(write) = writable {
            if !authenticated || !session.is_alive() {
                self.device_note("请先完成终端登录", true, cx);
                return;
            }
            let Some(link) = &self.devices.link else {
                return;
            };
            if !link.directory().connected {
                self.device_note("请先连接 RiftServer", true, cx);
                return;
            }
            if let Err(e) = session.publish(link, &title, write) {
                self.device_note(e, true, cx);
                return;
            }
        } else {
            session.unpublish();
        }
        self.devices.note.clear();
        cx.notify();
    }

    fn attach_remote(
        &mut self,
        id: EndpointId,
        share: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tabs.iter().position(|t| {
            t.remote()
                .is_some_and(|s| s.peer == id && s.share_id == share && s.is_alive())
        }) {
            self.select_tab(index);
            window.focus(&self.focus_handle, cx);
            cx.notify();
            return;
        }
        let Some(link) = &self.devices.link else {
            return;
        };
        let Some(peer) = link.directory().peers.into_iter().find(|p| p.id == id) else {
            return;
        };
        let Some(session) = peer.sessions.iter().find(|s| s.id == share) else {
            return;
        };
        match link.attach(id, share) {
            Ok(remote) => {
                let tab = self.alloc_tab_id();
                self.tabs.push(WorkspaceTab::remote_terminal(
                    tab,
                    format!("{} · {}", peer.name, session.title),
                    remote,
                ));
                self.select_tab(self.tabs.len() - 1);
                window.focus(&self.focus_handle, cx);
                cx.notify();
            }
            Err(e) => self.device_note(e.to_string(), true, cx),
        }
    }
}

async fn save_identity(vault: rift_desktop::CredentialVault, key: DeviceKey) -> Result<(), String> {
    let data = key.store().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || vault.set_password(&LoginKey::paired_device(), &data))
        .await
        .map_err(|_| "未能写入系统钥匙串")?
}

#[cfg(test)]
mod tests;

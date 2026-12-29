//! The optional account never owns the workspace or opens a terminal.
//! Terminal access and paired, standalone RiftServer devices are separate.
#[cfg(test)]
mod tests;
mod view;
use super::*;
use rift_account::{Account, DEFAULT_PORTAL, Directory, Prefer, Review, SyncResult, Vault};
use rift_desktop::{CredentialVault, LoginKey};
use std::sync::{Arc, mpsc};
use zeroize::{Zeroize, Zeroizing};

struct SystemVault(CredentialVault);
impl Vault for SystemVault {
    fn read(&self, slot: &str) -> anyhow::Result<Option<Zeroizing<String>>> {
        self.0
            .read_password(&LoginKey::reign(slot))
            .map_err(anyhow::Error::msg)
    }
    fn write(&self, slot: &str, secret: Option<&str>) -> anyhow::Result<()> {
        let key = LoginKey::reign(slot);
        match secret {
            Some(value) => self.0.set_password(&key, value),
            None => self.0.forget(&key),
        }
        .map_err(anyhow::Error::msg)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Confirm {
    Merge,
    Remove([u8; 32]),
    Leave,
}

pub(super) struct Panel {
    pub(super) origin: String,
    pub(super) name: String,
    pub(super) code: Zeroizing<String>,
    login: Option<Arc<Account>>,
    directory: Option<Directory>,
    review: Option<Review>,
    confirm: Option<Confirm>,
    origin_edit: bool,
    failed: bool,
    note: String,
    task: Option<tokio::task::AbortHandle>,
    authenticating: bool,
    serial: u64,
    user_code: Option<Zeroizing<String>>,
    reviewed: bool,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            origin: DEFAULT_PORTAL.into(),
            name: if cfg!(target_os = "macos") {
                "我的 Mac"
            } else if cfg!(windows) {
                "我的 Windows 电脑"
            } else {
                "我的 Linux 电脑"
            }
            .into(),
            code: Zeroizing::default(),
            login: None,
            directory: None,
            review: None,
            confirm: None,
            origin_edit: false,
            failed: false,
            note: String::new(),
            task: None,
            authenticating: false,
            serial: 0,
            user_code: None,
            reviewed: false,
        }
    }
}
impl Panel {
    pub(super) fn busy(&self) -> bool {
        self.task.is_some()
    }
    pub(super) fn library_busy(&self) -> bool {
        self.busy() || self.review.is_some() || self.confirm == Some(Confirm::Merge)
    }
    fn cancel(&mut self) {
        if self.authenticating
            && let Some(job) = self.task.take()
        {
            self.serial += 1;
            job.abort();
            self.authenticating = false;
            self.user_code = None;
            self.note.clear();
        }
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        self.cancel();
    }
}

enum Action {
    Create,
    Join,
    Invite,
    Refresh,
    Leave,
    Remove([u8; 32]),
    Sync(Option<Prefer>),
    Logout,
}
enum Outcome {
    Login(Arc<Account>, Option<Directory>, Option<String>),
    Devices(Directory),
    Invite(Zeroizing<String>),
    Library(Box<(ProfileStore, SyncResult)>),
    Exit(Option<String>),
    Left,
}

impl RiftApp {
    fn account_task(
        &mut self,
        label: &str,
        interactive: bool,
        work: impl Future<Output = anyhow::Result<Outcome>> + Send + 'static,
        prompts: Option<mpsc::Receiver<(String, Option<Zeroizing<String>>)>>,
        cx: &mut Context<Self>,
    ) {
        if self.reign.busy() {
            return;
        }
        let Ok(rt) = cloud::network() else {
            self.reign.note = "无法启动 Reign 客户端".into();
            self.reign.failed = true;
            cx.notify();
            return;
        };
        let task = rt.spawn(work);
        self.reign.serial += 1;
        self.reign.confirm = None;
        self.reign.failed = false;
        self.reign.authenticating = interactive;
        self.reign.task = Some(task.abort_handle());
        self.reign.note = label.into();
        let serial = self.reign.serial;
        cx.notify();
        cx.spawn(async move |this, cx| {
            while !task.is_finished() {
                if let Some(ref rx) = prompts
                    && let Ok((url, code)) = rx.try_recv()
                {
                    let _ = this.update(cx, |app, cx| {
                        if app.reign.serial != serial {
                            return;
                        }
                        if let Some(code) = code {
                            app.reign.user_code = Some(code);
                            app.reign.note = format!("在 {url} 核对授权码");
                        } else {
                            cx.open_url(&url);
                        }
                        cx.notify();
                    });
                }
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
            }
            let result = task
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("操作已停止")));
            let _ = this.update(cx, move |app, cx| {
                if app.reign.serial != serial {
                    return;
                }
                app.reign.task = None;
                app.reign.authenticating = false;
                app.reign.user_code = None;
                app.reign.note.clear();
                match result {
                    Err(err) => {
                        if rift_account::device_rejected(&err) {
                            app.reign.directory = None;
                            app.reign.reviewed = false;
                            app.reign.review = None;
                        }
                        app.reign.note = err.to_string();
                        app.reign.failed = true;
                    }
                    Ok(value) => app.finish_account(value, cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_account(&mut self, result: Outcome, cx: &mut Context<Self>) {
        match result {
            Outcome::Login(account, directory, warning) => {
                self.reign.origin = account.issuer().into();
                self.reign.login = Some(account);
                self.reign.directory = directory;
                self.reign.reviewed = false;
                self.reign.origin_edit = false;
                self.settings.settings_mut().reign_authorized = true;
                self.persist_settings();
                if let Some(note) = warning {
                    self.reign.failed = true;
                    self.reign.note = note;
                }
            }
            Outcome::Devices(directory) => {
                self.reign.directory = Some(directory);
            }
            Outcome::Left => {
                self.reign.directory = None;
                self.reign.review = None;
                self.reign.reviewed = false;
                self.reign.note = "已退出设备同步，本地连接保留".into();
            }
            Outcome::Invite(code) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(code.to_string()));
                self.reign.note = "配对码已复制，有效期 10 分钟，只可使用一次".into();
            }
            Outcome::Library(result) => {
                let (source, result) = *result;
                if self.store.profiles() != source.profiles()
                    || self.store.groups() != source.groups()
                    || self.store.sync_index() != source.sync_index()
                    || self.show_new_profile_modal
                {
                    self.reign.note = "本机连接有新改动，已保留。请重新同步。".into();
                    self.reign.failed = true;
                    return;
                }
                match result {
                    SyncResult::Review(review) => self.reign.review = Some(review),
                    SyncResult::Applied {
                        library,
                        revision,
                        changed,
                        uploaded,
                    } => {
                        if let Err(e) = library.save() {
                            self.reign.failed = true;
                            self.reign.note = format!("无法保存连接库，{e}");
                            return;
                        }
                        self.store = library;
                        if self.prune_system_hints() {
                            self.persist_settings();
                        }
                        self.reset_library_cursor();
                        self.reign.reviewed = true;
                        if let Some(d) = &mut self.reign.directory {
                            d.revision = revision;
                        }
                        self.reign.note = if changed == 0 && !uploaded {
                            "连接库已是最新".into()
                        } else {
                            format!("同步完成 · 版本 {revision} · 本机更新 {changed} 项")
                        };
                    }
                }
            }
            Outcome::Exit(note) => {
                let serial = self.reign.serial;
                self.reign = Panel::default();
                self.reign.serial = serial;
                self.settings.settings_mut().reign_authorized = false;
                self.persist_settings();
                if let Some(err) = note {
                    self.reign.failed = true;
                    self.reign.note = err;
                }
            }
        }
        if self.showing_reign() {
            self.set_focused_target(FocusedTarget::None);
            self.sync_text_editor();
        }
    }

    async fn account_ready(account: Account) -> anyhow::Result<Outcome> {
        let result = if account.paired()? {
            account.directory().await.map(Some)
        } else {
            Ok(None)
        };
        let (devices, warning) = match result {
            Ok(d) => (d, None),
            Err(e) => (None, Some(e.to_string())),
        };
        Ok(Outcome::Login(Arc::new(account), devices, warning))
    }

    pub(super) fn restore_reign(&mut self, cx: &mut Context<Self>) {
        let vault = Arc::new(SystemVault(self.vault.clone()));
        self.account_task(
            "正在恢复账号…",
            false,
            async move {
                match Account::restore("rift-desktop", vault).await? {
                    Some(a) => Self::account_ready(a).await,
                    None => Ok(Outcome::Exit(Some("授权已过期，请重新登录".into()))),
                }
            },
            None,
            cx,
        );
    }

    fn login_reign(&mut self, device_code: bool, cx: &mut Context<Self>) {
        if self.reign.login.is_some() || self.reign.busy() {
            return;
        }
        let vault = Arc::new(SystemVault(self.vault.clone()));
        let origin = self.reign.origin.trim();
        let origin = if origin.is_empty() {
            DEFAULT_PORTAL
        } else {
            origin
        }
        .to_string();
        let (tx, rx) = mpsc::channel();
        self.set_focused_target(FocusedTarget::None);
        self.account_task(
            if device_code {
                "正在申请授权码…"
            } else {
                "等待浏览器授权…"
            },
            true,
            async move {
                let account = Account::login(
                    "rift-desktop",
                    &origin,
                    vault,
                    device_code,
                    move |url, code| {
                        tx.send((url.to_string(), code.map(|c| Zeroizing::new(c.to_owned()))))
                            .map_err(|_| anyhow::anyhow!("登录已取消"))
                    },
                )
                .await?;
                Self::account_ready(account).await
            },
            Some(rx),
            cx,
        )
    }

    fn run_reign(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.reign.busy() {
            return;
        }
        let Some(user) = self.reign.login.clone() else {
            return;
        };
        if matches!(action, Action::Sync(_))
            && (self.devices.blocks_restart() || self.settings.settings().sync_connections)
        {
            self.reign.failed = true;
            self.reign.note = "请先在远程设备暂停独立 RiftServer 的自动同步，再同步到 Reign".into();
            cx.notify();
            return;
        }
        let source = self.store.clone();
        let name = self.reign.name.clone();
        let code = if matches!(action, Action::Join) {
            std::mem::take(&mut self.reign.code)
        } else {
            Zeroizing::default()
        };
        let pending = self.reign.review.take();
        self.set_focused_target(FocusedTarget::None);
        self.sync_text_editor();
        let msg = match action {
            Action::Logout => "正在退出…",
            Action::Sync(_) => "正在同步连接库…",
            _ => "正在核对设备…",
        };
        self.account_task(
            msg,
            false,
            async move {
                Ok(match action {
                    Action::Logout => {
                        Outcome::Exit(user.logout().await.err().map(|e| e.to_string()))
                    }
                    Action::Create => Outcome::Devices(user.pair(&name, None).await?),
                    Action::Join => Outcome::Devices(user.pair(&name, Some(&code)).await?),
                    Action::Invite => Outcome::Invite(user.invite().await?),
                    Action::Refresh => Outcome::Devices(user.directory().await?),
                    Action::Remove(id) => Outcome::Devices(user.remove(id).await?),
                    Action::Leave => {
                        user.leave().await?;
                        Outcome::Left
                    }
                    Action::Sync(choice) => {
                        let result = user.sync(&source, pending.zip(choice)).await?;
                        Outcome::Library(Box::new((source, result)))
                    }
                })
            },
            None,
            cx,
        )
    }

    pub(super) fn reign_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event.keystroke.key.as_str() {
            "escape" => {
                if self.reign.authenticating {
                    self.reign.cancel();
                } else if self.reign.confirm.take().is_none() && self.reign.review.take().is_none()
                {
                    self.reign.code.zeroize();
                    self.enter_library(false);
                    window.focus(&self.focus_handle, cx)
                }
            }
            "enter" if !self.reign.busy() => match self.focused_target {
                FocusedTarget::ReignOrigin => self.login_reign(false, cx),
                FocusedTarget::ReignCode => self.run_reign(Action::Join, cx),
                _ => {}
            },
            "tab" if self.reign.login.is_some() && self.reign.directory.is_none() => {
                self.set_focused_target(if self.focused_target == FocusedTarget::ReignName {
                    FocusedTarget::ReignCode
                } else {
                    FocusedTarget::ReignName
                });
                self.sync_text_editor();
            }
            "up" | "down" | "enter" => {}
            _ => return false,
        }
        true
    }
}

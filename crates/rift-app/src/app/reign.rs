//! The optional account never owns the workspace or opens a terminal.
#[cfg(test)]
mod tests;
mod view;
use super::*;
use rift_account::{Account, Directory, Login, Prefer, Review, SyncInput, SyncResult, Vault};
use rift_desktop::{CapturedCredentials, CredentialImport, CredentialVault, LoginKey};
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

use std::sync::OnceLock;
use tokio::runtime::Runtime;
fn network() -> Result<&'static Runtime, String> {
    static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("rift-reign")
                .build()
        })
        .as_ref()
        .map_err(|_| "无法启动同步服务".into())
}

struct SystemVault(CredentialVault);
impl Vault for SystemVault {
    fn lock_route(&self) -> anyhow::Result<Option<std::fs::File>> {
        self.0.lock_route().map_err(anyhow::Error::msg)
    }
    fn read(&self, slot: &str) -> anyhow::Result<Option<Zeroizing<String>>> {
        if slot == rift_account::ROUTE_DEVICE_SLOT {
            return self.0.read_route_device(slot).map_err(anyhow::Error::msg);
        }
        self.0
            .read_password(&LoginKey::reign(slot))
            .map_err(anyhow::Error::msg)
    }
    fn write(&self, slot: &str, secret: Option<&str>) -> anyhow::Result<()> {
        if slot == rift_account::ROUTE_DEVICE_SLOT {
            return self
                .0
                .save_route_device(
                    slot,
                    secret.ok_or_else(|| anyhow::anyhow!("不能移除设备密钥"))?,
                )
                .map_err(anyhow::Error::msg);
        }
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
    route_public: Option<String>,
    directory: Option<Directory>,
    review: Option<Review>,
    confirm: Option<Confirm>,
    pub(super) pin: String,
    pub(super) username: String,
    pub(super) password: Zeroizing<String>,
    request: Option<Login>,
    wants_sync: bool,
    include_keys: bool,
    remembered: bool,
    failed: bool,
    note: String,
    task: Option<tokio::task::AbortHandle>,
    authenticating: bool,
    serial: u64,
    reviewed: bool,
}
impl Default for Panel {
    fn default() -> Self {
        Self {
            origin: String::new(),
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
            route_public: None,
            directory: None,
            review: None,
            confirm: None,
            pin: String::new(),
            username: String::new(),
            password: Zeroizing::default(),
            request: None,
            wants_sync: false,
            include_keys: false,
            remembered: false,
            failed: false,
            note: String::new(),
            task: None,
            authenticating: false,
            serial: 0,
            reviewed: false,
        }
    }
}
impl Panel {
    pub(super) fn busy(&self) -> bool {
        self.task.is_some()
    }
    pub(super) fn leave_page(&mut self) {
        self.route_public = None;
        if self.origin.contains('#') {
            self.origin.zeroize();
        }
        self.include_keys = false;
        self.review = None;
        if self.authenticating
            || self.request.is_some()
            || !self.code.is_empty()
            || !self.password.is_empty()
        {
            self.cancel();
        }
        self.confirm = None;
    }
    fn cancel(&mut self) {
        self.password.zeroize();
        self.username.clear();
        self.pin.clear();
        self.code.zeroize();
        if let Some(pending) = self.request.take()
            && let Ok(rt) = network()
        {
            rt.spawn(pending.cancel());
        }
        if self.authenticating
            && let Some(job) = self.task.take()
        {
            self.serial += 1;
            job.abort();
            self.authenticating = false;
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
struct MergedLibrary {
    source: ProfileStore,
    library: ProfileStore,
    pending: CredentialImport,
    revision: u64,
    changed: usize,
    uploaded: bool,
    with_keys: bool,
}

enum Outcome {
    Challenge(Login),
    RoutePublic(String),
    Login(Arc<Account>, Option<Directory>, Option<String>),
    Devices(Directory),
    Invite(Zeroizing<String>),
    Review(Review),
    Library(Box<MergedLibrary>),
    Exit(Option<String>),
    Left,
}

impl RiftApp {
    fn account_task(
        &mut self,
        label: &str,
        interactive: bool,
        work: impl Future<Output = anyhow::Result<Outcome>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.reign.busy() {
            return;
        }
        let Ok(rt) = network() else {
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
                app.reign.note.clear();
                match result {
                    Err(err) => {
                        if rift_account::device_rejected(&err) {
                            app.reign.directory = None;
                            app.reign.reviewed = false;
                            app.reign.review = None;
                        }
                        app.reign.include_keys = false;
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
        let mut focus = FocusedTarget::None;
        match result {
            Outcome::RoutePublic(public) => {
                self.reign.route_public = Some(public);
                if self.reign.login.is_none() {
                    focus = FocusedTarget::ReignOrigin;
                }
            }
            Outcome::Challenge(request) => {
                if !self.showing_reign() {
                    if let Ok(rt) = network() {
                        rt.spawn(request.cancel());
                    }
                    return;
                }
                focus = match &request {
                    Login::Link(_) => {
                        self.reign.origin.zeroize();
                        self.reign.route_public = None;
                        FocusedTarget::None
                    }
                    Login::Verify(_) => FocusedTarget::ReignPin,
                    Login::Consent(auth) => {
                        self.reign.origin = auth.address().to_owned();
                        FocusedTarget::ReignUser
                    }
                };
                if let Login::Consent(auth) = &request {
                    let serial = self.reign.serial;
                    let ttl = auth.remaining();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(ttl).await;
                        let _ = this.update(cx, |app, cx| {
                            if app.reign.serial == serial
                                && matches!(app.reign.request, Some(Login::Consent(_)))
                            {
                                app.cancel_login(cx);
                                app.reign.failed = true;
                                app.reign.note = "授权请求已超时，请重新连接".into();
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }
                self.reign.request = Some(request);
            }
            Outcome::Login(account, directory, warning) => {
                self.reign.origin = account.address().to_owned();
                self.reign.login = Some(account);
                self.reign.directory = directory;
                self.reign.reviewed = false;
                self.reign.request = None;
                self.reign.username.clear();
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
                self.reign.include_keys = false;
                self.reign.directory = None;
                self.reign.review = None;
                self.reign.reviewed = false;
                self.reign.note = "已退出设备同步，本地连接保留".into();
            }
            Outcome::Invite(code) => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(code.to_string()));
                self.reign.note = "配对码已复制，有效期 10 分钟，只可使用一次".into();
            }
            Outcome::Review(review) => {
                if self.showing_reign() {
                    self.reign.review = Some(review);
                }
            }
            Outcome::Library(result) => {
                let MergedLibrary {
                    source,
                    library,
                    pending,
                    revision,
                    changed,
                    uploaded,
                    with_keys,
                } = *result;
                self.reign.include_keys = false;
                if self.store.profiles() != source.profiles()
                    || self.store.groups() != source.groups()
                    || self.store.sync_index() != source.sync_index()
                    || self.show_new_profile_modal
                {
                    self.reign.note = "本机连接有新改动，已保留。请重新同步。".into();
                    self.reign.failed = true;
                    return;
                }
                if let Err(e) = pending.commit(&mut self.settings, &library) {
                    self.reign.failed = true;
                    self.reign.note = e;
                    return;
                }
                self.store = library;
                self.hide_credential();
                if with_keys {
                    self.refresh_local_keys(cx);
                }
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
                } else if changed == 0 {
                    format!("已加密上传 · 版本 {revision}")
                } else {
                    format!("同步完成 · 版本 {revision} · 本机更新 {changed} 项")
                };
            }
            Outcome::Exit(note) => {
                let serial = self.reign.serial;
                let origin = std::mem::take(&mut self.reign.origin);
                self.reign = Panel::default();
                self.reign.origin = origin;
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
            self.set_focused_target(focus);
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
            cx,
        );
    }

    pub(in crate::app) fn focus_reign(&mut self, cx: &mut Context<Self>) {
        self.set_focused_target(if self.reign.login.is_none() && !self.reign.busy() {
            FocusedTarget::ReignOrigin
        } else {
            FocusedTarget::None
        });
        if !self.reign.remembered && self.reign.login.is_none() && self.reign.origin.is_empty() {
            self.reign.remembered = true;
            let vault = SystemVault(self.vault.clone());
            cx.spawn(async move |this, cx| {
                let saved = cx
                    .background_executor()
                    .spawn(async move { Account::last_address(&vault) })
                    .await;
                if let Ok(Some(address)) = saved {
                    let _ = this.update(cx, |app, cx| {
                        if app.reign.origin.is_empty()
                            && app.reign.request.is_none()
                            && !app.reign.busy()
                            && app.reign.login.is_none()
                        {
                            app.reign.origin = address;
                            if app.focused_target == FocusedTarget::ReignOrigin {
                                app.sync_text_editor();
                                app.text_editor.select_all();
                            }
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
    }

    fn show_route_public(&mut self, cx: &mut Context<Self>) {
        if self.reign.route_public.take().is_some() {
            cx.notify();
            return;
        }
        let vault = SystemVault(self.vault.clone());
        self.account_task(
            "正在读取设备公钥…",
            true,
            async move {
                Ok(Outcome::RoutePublic(
                    Account::route_public_key(&vault).await?,
                ))
            },
            cx,
        );
    }

    fn paste_route(&mut self, cx: &mut Context<Self>) {
        let Some(raw) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.reign.failed = true;
            self.reign.note = "剪贴板中没有 Route 链接".into();
            cx.notify();
            return;
        };
        let text = raw.trim();
        if !text.starts_with("route://") || text.len() > 2300 || text.contains(['\r', '\n']) {
            self.reign.failed = true;
            self.reign.note = "请粘贴一个完整的 Route 地址或链接".into();
            cx.notify();
            return;
        }
        self.reign.origin = text.into();
        self.reign.failed = false;
        self.reign.note.clear();
        self.set_focused_target(FocusedTarget::ReignOrigin);
        self.sync_text_editor();
        // A paste may preview a link but can never dial a bare endpoint.
        if text.contains('#') {
            self.login_reign(false, cx);
        }
        cx.notify();
    }

    fn cancel_login(&mut self, cx: &mut Context<Self>) {
        self.reign.cancel();
        self.reign.note.clear();
        self.reign.failed = false;
        self.text_editor.clear_secret();
        self.focus_reign(cx);
        self.sync_text_editor();
        cx.notify();
    }

    fn login_reign(&mut self, recheck: bool, cx: &mut Context<Self>) {
        if self.reign.busy() {
            return;
        }
        let request = self.reign.request.take();
        let valid = match &request {
            Some(Login::Link(_)) => true,
            Some(Login::Verify(_)) => !self.reign.pin.trim().is_empty(),
            Some(Login::Consent(_)) => {
                !self.reign.username.trim().is_empty() && !self.reign.password.is_empty()
            }
            None => !self.reign.origin.trim().is_empty(),
        };
        if !valid {
            self.reign.note = match &request {
                Some(Login::Link(_)) => unreachable!(),
                Some(Login::Verify(_)) => "请填写管理员提供的指纹",
                Some(Login::Consent(_)) => "请填写账号和密码",
                None => "请填写 Reign 服务器地址",
            }
            .into();
            self.reign.failed = true;
            self.reign.request = request;
            cx.notify();
            return;
        }
        let origin = Zeroizing::new(self.reign.origin.trim().to_owned());
        let vault = Arc::new(SystemVault(self.vault.clone()));
        let sync = self.reign.wants_sync;
        let current = self.reign.login.clone();
        let username = self.reign.username.trim().to_owned();
        let pin = std::mem::take(&mut self.reign.pin);
        let password = std::mem::take(&mut self.reign.password);
        self.text_editor.clear_secret();
        self.set_focused_target(FocusedTarget::None);
        self.sync_text_editor();
        let submitting = matches!(request, Some(Login::Consent(_)));
        let preview = request.is_none() && current.is_none() && origin.contains('#');
        if preview {
            self.reign.origin.zeroize();
        }
        self.account_task(
            if preview {
                "正在读取连接信息…"
            } else if submitting {
                "正在登录…"
            } else {
                "正在连接 Reign…"
            },
            !submitting,
            async move {
                let next = match request {
                    Some(Login::Link(link)) => link.confirm().await?,
                    Some(Login::Verify(probe)) => probe.verify(&pin).await?,
                    Some(Login::Consent(authorization)) => {
                        return Self::account_ready(
                            authorization.approve(&username, password).await?,
                        )
                        .await;
                    }
                    None => {
                        if let Some(user) = current {
                            Login::enable_sync(user).await?
                        } else {
                            Login::start("rift-desktop", &origin, vault, sync, recheck).await?
                        }
                    }
                };
                Ok(Outcome::Challenge(next))
            },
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
        let source = self.store.clone();
        let with_keys = self.reign.include_keys;
        let vault = self.vault.clone();
        let identities = self.settings.settings().login_identities.clone();
        let directory = self
            .settings
            .path()
            .and_then(|p| p.parent())
            .map(|p| p.join("ssh-keys"));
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
                        let (source, captured) = tokio::task::spawn_blocking(move || {
                            let data = CapturedCredentials::capture(
                                vault, &source, identities, with_keys,
                            )?;
                            Ok::<_, String>((source, data))
                        })
                        .await?
                        .map_err(anyhow::Error::msg)?;
                        let input = SyncInput::saved(&source, &captured.data, with_keys);
                        match user.sync_saved(input, pending.zip(choice)).await? {
                            SyncResult::Review(review) => Outcome::Review(review),
                            SyncResult::Applied {
                                mut library,
                                credentials,
                                revision,
                                uploaded,
                                changed,
                            } => {
                                let (library, pending) = tokio::task::spawn_blocking(move || {
                                    let imports = captured.stage(
                                        &mut library,
                                        &credentials,
                                        directory.as_deref(),
                                    )?;
                                    Ok::<_, String>((library, imports))
                                })
                                .await?
                                .map_err(anyhow::Error::msg)?;
                                Outcome::Library(Box::new(MergedLibrary {
                                    source,
                                    library,
                                    pending,
                                    revision,
                                    uploaded,
                                    changed,
                                    with_keys,
                                }))
                            }
                        }
                    }
                })
            },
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
                if self.reign.authenticating || self.reign.request.is_some() {
                    self.cancel_login(cx);
                } else if self.reign.confirm.take().is_some() || self.reign.review.take().is_some()
                {
                    self.reign.include_keys = false;
                    cx.notify();
                } else {
                    self.reign.code.zeroize();
                    self.enter_library(false);
                    window.focus(&self.focus_handle, cx)
                }
            }
            "enter" if !self.reign.busy() => match self.focused_target {
                FocusedTarget::ReignOrigin
                | FocusedTarget::ReignPin
                | FocusedTarget::ReignPassword => self.login_reign(false, cx),
                FocusedTarget::ReignUser => {
                    self.set_focused_target(FocusedTarget::ReignPassword);
                    self.sync_text_editor();
                }
                FocusedTarget::ReignCode => self.run_reign(Action::Join, cx),
                _ => {}
            },
            "tab" if matches!(self.reign.request, Some(Login::Consent(_))) => {
                self.set_focused_target(if self.focused_target == FocusedTarget::ReignUser {
                    FocusedTarget::ReignPassword
                } else {
                    FocusedTarget::ReignUser
                });
                self.sync_text_editor();
            }
            "tab"
                if self.reign.login.as_ref().is_some_and(|a| a.sync_enabled())
                    && self.reign.request.is_none()
                    && self.reign.directory.is_none() =>
            {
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

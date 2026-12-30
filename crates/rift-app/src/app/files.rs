//! File workspace controllers. Network I/O and disk operations never run on the GPUI thread.
mod actions;
mod clipboard;
mod columns;
mod dialog;
mod edits;
mod layout;
mod marquee;
mod send;
mod send_view;
mod terminal_gestures;
pub(super) use send::{SendTarget, TerminalPick, cwd_for_pid};
pub(super) use terminal_gestures::TerminalIntent;
mod ssh;
mod ssh_auth;
mod transfers;
mod view;
use clipboard::FileClipboard;
use transfers::TransferRequest;

use super::*;
use crate::file_browser::{SortBy, TransferJob, kind_label};
use crate::session_tab::{FilePreview, preview_body};
use gpui::{
    AppContext, ClickEvent, FontWeight, MouseDownEvent, Pixels, Point, UniformListScrollHandle,
    relative,
};
use rift_core::{FileEntry, FileKind, SessionAuth, SftpConfig};
use rift_protocols::transfer::{self, Progress, Route};
use std::collections::BTreeMap;

type Side = usize;
type TransferSource = (Arc<dyn RemoteFs>, Arc<[FileEntry]>);

enum FileLogin {
    Storage(SessionAuth, bool),
    Shared(Arc<rift_desktop::SshLink>),
    Subsystem(Box<ssh::FileConnection>),
}

struct AuthPrompt {
    ssh: Option<rift_desktop::SshPrompt>,
    key_picker: Option<ssh_auth::KeyPicker>,
    side: Option<Side>,
    profile: ConnectionProfile,
    auth: SessionAuth,
    message: String,
    confirm_key: bool,
    remember: bool,
    vault_unavailable: bool,
}

impl AuthPrompt {
    fn can_retry_vault(&self) -> bool {
        self.vault_unavailable
            && self.ssh.is_none()
            && !self.confirm_key
            && self.auth.username.is_empty()
            && self.auth.password.is_empty()
            && self.auth.token.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Create,
    Rename,
    Delete,
    Connect,
}

enum Popup {
    Locations(Side, Point<Pixels>),
    Actions(Side, Point<Pixels>, Option<String>),
    Dialog(Side, Action),
    Preview(Box<FilePreview>),
    Paths(Box<send::PathDialog>),
}

#[derive(Default)]
pub(super) struct FileUi {
    waiting: Vec<ssh::Mount>,
    // Transfers started in a closing SSH companion pane keep their own
    // cancellation and progress state, without replacing either pinned pane.
    detached: BTreeMap<u64, TransferJob>,
    /// Completed transfers remain available from the dedicated transfer
    /// workspace as a short in-memory history.
    history: std::collections::VecDeque<TransferJob>,
    next_job: u64,
    pending_send: Option<send::PendingSend>,
    pub(super) picked: Option<(TerminalPick, bool)>,
    selection_drag: Option<terminal_gestures::SelectionDrag>,
    selection_scroll: Option<gpui::Task<()>>,
    pub(super) intent: TerminalIntent,
    opening: Option<Arc<AtomicBool>>,
    // The system viewer may read these copies after the originating tab closes.
    opened_copies: Vec<tempfile::TempDir>,
    edits: edits::Edits,
    pub(super) selection_count: std::cell::Cell<usize>,
    // File panes still accept Ctrl-click for toggling on macOS. GPUI
    // translates these presses to right clicks. Terminal links ignore them.
    pub(super) control_down: bool,
    /// App-local file clipboard. The OS clipboard receives path text for
    /// interoperability while this retains the provider and selected entries.
    clipboard: Option<FileClipboard>,
    // Pending mounts also participate in bookmark reuse before the first
    // response or authentication dialog arrives.
    mounting: BTreeMap<(u64, Side), (u64, ConnectionProfile)>,
    pub(super) ssh_warning: BTreeMap<u64, String>,
    auth: BTreeMap<u64, AuthPrompt>,
    pending_keys: Vec<ssh_auth::PendingKey>,
    scroll: BTreeMap<(u64, Side), UniformListScrollHandle>,
    popup: Option<Popup>,
    pub(super) input: String,
    error: Option<String>,
    resizing: bool,
    column_drag: Option<columns::ColumnDrag>,
    marquee: Option<marquee::Marquee>,
    marquee_scroll: Option<gpui::Task<()>>,
    thumb_drag: Option<(Side, Pixels)>,
    follow_task: Option<gpui::Task<()>>,
    follow_id: Option<u64>,
    pub(super) shell_directory: Option<(u64, String)>,
    shell_names: crate::terminal_listing::Names,
    panel_width: Option<f32>,
    reveal: Option<layout::Reveal>,
}

impl FileUi {
    pub(super) fn detached_busy(&self) -> bool {
        self.detached.values().any(|job| job.result.is_none())
    }

    pub(super) fn close_tab_transfers(&mut self, tab: &mut WorkspaceTab) {
        let ssh = matches!(&tab.kind, TabKind::LocalTerminal { ssh: Some(_), .. });
        let id = tab.id;
        if let Some(browser) = tab.files_mut().filter(|b| b.transferring()) {
            let job = browser.transfer.take().unwrap();
            if ssh {
                self.detached.insert(id, job);
            } else {
                job.cancel.store(true, Ordering::Release);
            }
        }
    }

    pub(super) fn blocks_restart(&self) -> bool {
        self.opening.is_some()
            || self.detached_busy()
            || self.pending_send.is_some()
            || self.edits.active()
            || !self.mounting.is_empty()
            || !self.waiting.is_empty()
            || !self.auth.is_empty()
            || !self.pending_keys.is_empty()
            || matches!(self.popup, Some(Popup::Dialog(..) | Popup::Paths(_)))
    }

    fn ctrl_click(&self, event: &MouseDownEvent) -> bool {
        cfg!(target_os = "macos")
            && event.button == MouseButton::Right
            && self.control_down
            && !event.modifiers.control
    }

    pub(super) fn sweeping(&self) -> bool {
        self.marquee
            .as_ref()
            .is_some_and(marquee::Marquee::selecting)
    }

    pub(super) fn awaiting_auth(&self, id: u64) -> bool {
        self.auth.contains_key(&id)
    }

    pub(super) fn reset_auth(&mut self, id: u64) {
        self.auth.remove(&id);
        self.pending_keys.retain(|k| k.tab != id);
        if self
            .pending_send
            .as_ref()
            .is_some_and(|p| p.target == id || p.pick.tab == id)
        {
            self.pending_send = None;
        }
    }

    fn cancel_open(&mut self) -> bool {
        if let Some(cancel) = self.opening.take() {
            cancel.store(true, Ordering::Release);
            return true;
        }
        false
    }

    pub(super) fn forget(&mut self, id: u64) {
        if self.reveal.is_some_and(|r| r.tab == id) {
            self.reveal = None;
        }
        if self.marquee.as_ref().is_some_and(|drag| drag.tab == id) {
            self.marquee = None;
            self.marquee_scroll = None;
        }
        self.reset_auth(id);
        self.mounting.retain(|(tab, _), _| *tab != id);
        self.ssh_warning.remove(&id);
        self.waiting.retain(|m| m.destination != id);
        self.scroll.retain(|(tab, _), _| *tab != id);
        self.cancel_open();
        self.popup = None;
    }
}

#[derive(Clone)]
struct DragFile {
    tab_id: u64,
    side: Side,
    generation: u64,
    entries: Arc<[FileEntry]>,
}

// Capture intent at press time even if the modifier is released a moment
// before mouse-up. This also keeps a drag from toggling a selected entry.
fn selection_modifiers(event: &ClickEvent) -> gpui::Modifiers {
    match event {
        ClickEvent::Mouse(mouse) => mouse.down.modifiers,
        _ => event.modifiers(),
    }
}

fn batch_label(first: &str, count: usize) -> String {
    if count == 1 {
        first.to_owned()
    } else {
        format!("{first} 等 {count} 项")
    }
}

fn as_storage_profile(p: ConnectionProfile) -> Option<ConnectionProfile> {
    (p.kind() == ProtocolKind::Ssh || p.kind().supports_filesystem()).then_some(p)
}

impl RiftApp {
    pub(super) fn transfer_index(&self) -> Option<usize> {
        self.tabs.iter().position(WorkspaceTab::is_transfer)
    }

    pub(super) fn enter_transfers(&mut self) {
        let index = self.transfer_index().unwrap_or_else(|| {
            let id = self.alloc_tab_id();
            self.tabs.push(WorkspaceTab::file_tab(
                id,
                "文件传输".into(),
                FileBrowser::empty(LEFT),
            ));
            self.tabs.len() - 1
        });
        self.select_tab(index);
    }

    fn reset_file_side(&mut self, id: u64, side: Side) {
        if self
            .file_ui
            .auth
            .get(&id)
            .is_some_and(|a| a.side.unwrap_or(RIGHT) == side)
        {
            self.file_ui.auth.remove(&id);
        }
        if self
            .file_ui
            .pending_send
            .as_ref()
            .is_some_and(|p| p.target == id && p.side == side)
        {
            self.file_ui.pending_send = None;
        }
        self.file_ui.scroll.remove(&(id, side));
        self.file_ui.mounting.remove(&(id, side));
        self.file_ui
            .waiting
            .retain(|m| m.destination != id || m.side != side);
        self.file_ui.popup = None;
        self.cancel_file_resize();
        self.cancel_marquee(false);
    }

    /// Both direct profile opens and the session picker enter this same
    /// workspace. A retired network connection is released off the UI thread.
    pub(super) fn storage_destination(
        &mut self,
        profile: ConnectionProfile,
    ) -> (u64, Option<FilePane>) {
        let (index, old) = if let Some(index) = self.transfer_index() {
            self.reset_file_side(self.tabs[index].id, RIGHT);
            (index, Some(self.tabs[index].request_storage(profile)))
        } else {
            let id = self.alloc_tab_id();
            self.tabs
                .push(WorkspaceTab::open_remote_profile(id, profile));
            (self.tabs.len() - 1, None)
        };
        self.select_tab(index);
        (self.tabs[index].id, old)
    }

    /// A saved location may be on either side, even while the other one is
    /// waiting for authentication. Matching the endpoint alone is insufficient
    /// because different bookmarks may use different credentials.
    pub(super) fn storage_position(&self, profile: &ConnectionProfile) -> Option<(usize, Side)> {
        let index = self.transfer_index()?;
        let tab = &self.tabs[index];
        let matches = |p: &ConnectionProfile| p.id == profile.id && p.config == profile.config;
        if let TabKind::RemoteProfile {
            profile: pending, ..
        } = &tab.kind
            && matches(pending)
        {
            return Some((index, RIGHT));
        }
        let browser = tab.files()?;
        let side =
            [browser.active, 1 - browser.active]
                .into_iter()
                .find(|&side| {
                    let pane = &browser.panes[side];
                    (!pane.choose_server && pane.profile.as_ref().is_some_and(matches))
                        || self.file_ui.mounting.get(&(tab.id, side)).is_some_and(
                            |(generation, p)| *generation == pane.generation && matches(p),
                        )
                        || self
                            .file_ui
                            .auth
                            .get(&tab.id)
                            .is_some_and(|a| a.side == Some(side) && matches(&a.profile))
                })?;
        Some((index, side))
    }

    pub(super) fn reuse_storage_tab(&mut self, profile: &ConnectionProfile) -> bool {
        let Some((index, side)) = self.storage_position(profile) else {
            return false;
        };
        self.select_tab(index);
        self.tabs[index].files_mut().unwrap().active = side;
        true
    }

    pub(super) fn can_retry_storage(&self, id: u64) -> bool {
        !self.file_ui.auth.contains_key(&id)
            && self.tabs.iter().any(|tab| {
                tab.id == id
                    && matches!(tab.kind, TabKind::RemoteProfile { .. })
                    && tab
                        .files()
                        .is_some_and(|b| b.panes[RIGHT].loading.is_none())
            })
    }

    pub(super) fn restore_auth_focus(&mut self) {
        let Some(prompt) = self.active_tab().and_then(|t| self.file_ui.auth.get(&t.id)) else {
            return;
        };
        self.focused_target = if !prompt.needs_secret() {
            FocusedTarget::None
        } else if prompt.profile.kind() == ProtocolKind::S3 && prompt.auth.username.is_empty() {
            FocusedTarget::AuthId
        } else {
            FocusedTarget::AuthSecret
        };
        self.sync_text_editor();
    }

    fn file_pane(&self, side: Side) -> Option<&FilePane> {
        self.active_tab()?.files()?.panes.get(side)
    }

    pub(super) fn file_pane_mut(&mut self, side: Side) -> Option<&mut FilePane> {
        self.active_tab_mut()?.files_mut()?.panes.get_mut(side)
    }

    #[cfg(unix)]
    pub(super) fn active_authentication(&self) -> bool {
        self.file_ui.popup.is_some()
            || self
                .active_tab()
                .is_some_and(|t| self.file_ui.auth.contains_key(&t.id))
    }
    pub(super) fn auth_mut(&mut self) -> Option<&mut SessionAuth> {
        let id = self.active_tab()?.id;
        self.file_ui.auth.get_mut(&id).map(|p| &mut p.auth)
    }

    fn dismiss_file_popup(&mut self) {
        self.file_ui.popup = None;
        self.file_ui.error = None;
        self.file_ui.input.clear();
        if let Some(id) = self.active_tab().map(|t| t.id)
            && let Some(prompt) = self.file_ui.auth.remove(&id)
        {
            if self
                .file_ui
                .pending_send
                .as_ref()
                .is_some_and(|p| p.target == id)
            {
                self.file_ui.pending_send = None;
            }
            if let Some(side) = prompt.side
                && prompt.ssh.is_some()
            {
                self.cancel_file_login(side);
            }
        }
        self.restore_workspace_focus();
        self.sync_text_editor();
    }

    pub(super) fn connect_files(
        &mut self,
        id: u64,
        side: Option<Side>,
        profile: ConnectionProfile,
        auth: SessionAuth,
        cx: &mut Context<Self>,
    ) {
        self.connect_files_using(id, side, profile, FileLogin::Storage(auth, true), cx);
    }

    fn connect_files_using(
        &mut self,
        id: u64,
        side: Option<Side>,
        profile: ConnectionProfile,
        login: FileLogin,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = profile.validate() {
            self.status_message = e.to_string();
            cx.notify();
            return;
        }
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        let generation = if let Some(side) = side {
            let Some(browser) = tab.files_mut() else {
                return;
            };
            let pane = &mut browser.panes[side];
            pane.generation += 1;
            pane.loading = Some("正在连接…".into());
            pane.last_error = None;
            self.file_ui
                .mounting
                .insert((id, side), (pane.generation, profile.clone()));
            pane.generation
        } else {
            if let Some(files) = tab.files_mut() {
                files.panes[RIGHT].loading = Some("正在连接…".into());
            }
            if let TabKind::RemoteProfile {
                last_error,
                probe_report,
                ..
            } = &mut tab.kind
            {
                *last_error = None;
                *probe_report = None;
            }
            tab.operation_id += 1;
            tab.operation_id
        };
        tab.loading = Some("正在连接…".into());
        self.status_message = format!("正在连接 {}…", profile.name);
        let vault = self.vault.clone();
        cx.spawn(async move |this, cx| {
            let (result, profile, auth, remember, warning) = cx
                .background_executor()
                .spawn(async move {
                    let mut warning = None;
                    let (mut result, mut auth, remember) = match login {
                        FileLogin::Storage(mut auth, remember) => {
                            let result = rift_desktop::open_saved_storage(&profile, &mut auth, &vault, remember, &mut warning)
                                .map(|fs| FilePane::new(Arc::from(fs), Some(profile.clone())));
                            (result, auth, remember)
                        }
                        FileLogin::Shared(link) => {
                            (ssh::shared_pane(link, &profile), SessionAuth::default(), false)
                        }
                        FileLogin::Subsystem(connection) => {
                            warning = connection.link.take_warning();
                            (connection.finish(), SessionAuth::default(), false)
                        }
                    };
                    auth.password.clear();
                    auth.token.clear();
                    if let Ok(pane) = &mut result {
                        pane.load();
                    }
                    (result, profile, auth, remember, warning)
                })
                .await;
            let mut response = Some(result);
            let mut retired = None;
            let _ = this.update(cx, |app, cx| {
                let active = app.active_tab().is_some_and(|t| t.id == id);
                let Some(tab) = app.tabs.iter_mut().find(|t| t.id == id) else {
                    return;
                };
                if let Some(side) = side {
                    let Some(browser) = tab.files_mut() else {
                        return;
                    };
                    if app.file_ui.mounting.get(&(id, side)).is_some_and(|(g, _)| *g == generation) {
                        app.file_ui.mounting.remove(&(id, side));
                    }
                    if browser.panes[side].generation != generation {
                        return;
                    }
                    browser.panes[side].loading = None;
                } else {
                    if tab.operation_id != generation || !matches!(tab.kind, TabKind::RemoteProfile { .. }) {
                        return;
                    }
                    if let Some(browser) = tab.files_mut() {
                        browser.panes[RIGHT].loading = None;
                    }
                }
                tab.loading = tab.files().and_then(|b| b.panes.iter().find_map(|p| p.loading.clone()));
                match response.take().unwrap() {
                    Ok(mut pane) => {
                        let mut warning = warning;
                        // Remove legacy access IDs only after this exact profile
                        // authenticated and its credential update succeeded.
                        if warning.is_none()
                            && matches!(&profile.config, ConnectionConfig::S3(cfg) if cfg.access_key_id.is_some())
                            && let Some(mut saved) = app.store.get(&profile.id).filter(|p| p.config == profile.config).cloned()
                            && let ConnectionConfig::S3(s3) = &mut saved.config
                        {
                            s3.access_key_id = None;
                            let mut cleaned = app.store.clone();
                            match cleaned.upsert(saved.clone()).and_then(|()| cleaned.save()) {
                                Ok(()) => {
                                    app.store = cleaned;
                                    pane.profile = Some(saved.clone());
                                    if side.is_none() {
                                        tab.source_profile = Some(saved);
                                    }
                                }
                                Err(e) => warning = Some(format!("未能清除旧配置中的访问密钥 ID，{e}")),
                            }
                        }
                        if pane.last_error.is_none() {
                            pane.last_error = warning;
                        }
                        let error = pane.last_error.clone();
                        if let Some(side) = side {
                            let browser = tab.files_mut().unwrap();
                            pane.generation = generation;
                            retired = Some(std::mem::replace(&mut browser.panes[side], pane));
                            browser.active = side;
                            browser.follow = false;
                        } else {
                            tab.attach_storage(pane);
                        }
                        app.file_ui.scroll.remove(&(id, side.unwrap_or(RIGHT)));
                        app.remember_profile(&profile);
                        if active {
                            app.status_message =
                                error.unwrap_or_else(|| format!("已连接 {}", profile.name));
                        }
                    }
                    Err(err) => {
                        let vault_unavailable = warning.is_some();
                        let message = if let Some(warning) = warning {
                            format!("{warning}。{err}")
                        } else {
                            err.to_string()
                        };
                        let challenge = matches!(
                            err,
                            ProtocolError::AuthRequired(_) | ProtocolError::UntrustedHost(_)
                        );
                        if side.is_none() && let TabKind::RemoteProfile {
                            last_error,
                            ..
                        } = &mut tab.kind
                        {
                            *last_error = (!challenge).then(|| message.clone());
                        }
                        if let Some(side) = side
                            && let Some(browser) = tab.files_mut()
                        {
                            browser.panes[side].last_error = (!challenge).then(|| message.clone());
                        }
                        if active {
                            app.status_message = message.clone();
                        }
                        if challenge {
                            let mut next = SessionAuth {
                                username: auth.username,
                                trusted_fingerprint: auth.trusted_fingerprint,
                                ..Default::default()
                            };
                            let confirm_key = if let ProtocolError::UntrustedHost(key) = err {
                                next.trusted_fingerprint = key;
                                true
                            } else {
                                false
                            };
                            if let ConnectionConfig::S3(s3) = &profile.config
                                && next.username.is_empty()
                            {
                                next.username = s3.access_key_id.clone().unwrap_or_default();
                            }
                            if active {
                                app.focused_target = if confirm_key {
                                    FocusedTarget::None
                                } else if profile.kind() == ProtocolKind::S3
                                    && next.username.is_empty()
                                {
                                    FocusedTarget::AuthId
                                } else {
                                    FocusedTarget::AuthSecret
                                };
                                app.file_ui.popup = None;
                            }
                            app.file_ui.auth.insert(
                                id,
                                AuthPrompt {
                                    ssh: None,
                    key_picker: None,
                                    side,
                                    profile,
                                    auth: next,
                                    message,
                                    confirm_key,
                                    remember,
                                    vault_unavailable,
                                },
                            );
                        }
                    }
                }
                cx.notify();
            });
            // A stale/background connection can have a blocking process destructor.
            if response.is_some() || retired.is_some() {
                cx.background_executor()
                    .spawn(async move { drop((response, retired)) })
                    .await;
            }
        })
        .detach();
        cx.notify();
    }

    pub(super) fn navigate_file_pane(
        &mut self,
        id: u64,
        side: Side,
        path: String,
        nav: Navigation,
        cx: &mut Context<Self>,
    ) {
        if self
            .file_ui
            .marquee
            .as_ref()
            .is_some_and(|d| d.tab == id && d.side == side)
        {
            self.cancel_marquee(true);
        }
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) else {
            return;
        };
        let Some(browser) = tab.files_mut() else {
            return;
        };
        let pane = &mut browser.panes[side];
        if pane.choose_server {
            return;
        }
        if !matches!(nav, Navigation::Refresh) {
            browser.follow = false;
        }
        pane.generation += 1;
        let generation = pane.generation;
        let fs = Arc::clone(&pane.fs);
        pane.loading = Some("正在读取目录…".into());
        tab.loading = pane.loading.clone();
        cx.spawn(async move |this, cx| {
            let (path, result) = cx
                .background_executor()
                .spawn(async move {
                    let result = fs.list_dir(&path);
                    (path, result)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let Some(tab) = app.tabs.iter_mut().find(|t| t.id == id) else {
                    return;
                };
                let Some(browser) = tab.files_mut() else {
                    return;
                };
                let pane = &mut browser.panes[side];
                if pane.generation != generation {
                    return;
                }
                pane.loading = None;
                match result {
                    Ok(entries) => {
                        if pane.current_path != path {
                            app.file_ui.scroll.remove(&(id, side));
                        }
                        let reveal = pane
                            .received
                            .as_ref()
                            .is_some_and(|path| !pane.entries.iter().any(|e| e.path == *path));
                        pane.accept(path, entries, nav);
                        if reveal
                            && let Some(path) = &pane.received
                            && let Some(row) = pane
                                .visible_indices()
                                .iter()
                                .position(|&idx| pane.entries[idx].path == *path)
                            && let Some(scroll) = app.file_ui.scroll.get(&(id, side))
                        {
                            scroll.scroll_to_item(
                                row + usize::from(pane.parent().is_some()),
                                gpui::ScrollStrategy::Nearest,
                            );
                        }
                    }
                    Err(err) => pane.last_error = Some(err.to_string()),
                }
                tab.loading = browser.panes.iter().find_map(|p| p.loading.clone());
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn navigate_active_dir_async(&mut self, path: String, cx: &mut Context<Self>) {
        if let Some(tab) = self.active_tab()
            && let Some(browser) = tab.files()
        {
            self.navigate_file_pane(tab.id, browser.active, path, Navigation::Visit, cx);
        }
    }

    fn navigate(&mut self, side: Side, path: String, nav: Navigation, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        if let Some(files) = tab.files_mut() {
            files.active = side;
        }
        let id = tab.id;
        self.navigate_file_pane(id, side, path, nav, cx);
    }

    fn refresh(&mut self, id: u64, side: Side, cx: &mut Context<Self>) {
        if let Some(files) = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .and_then(WorkspaceTab::files)
        {
            let pane = &files.panes[side];
            if !pane.choose_server && pane.loading.is_none() {
                self.navigate_file_pane(
                    id,
                    side,
                    pane.current_path.clone(),
                    Navigation::Refresh,
                    cx,
                );
            }
        }
    }

    pub fn preview_active_file_async(&mut self, entry: FileEntry, cx: &mut Context<Self>) {
        let Some(tab) = self.active_tab_mut() else {
            return;
        };
        let id = tab.id;
        let Some(browser) = tab.files_mut() else {
            return;
        };
        let side = browser.active;
        let pane = browser.current_mut();
        if pane.loading.is_some() {
            return;
        }
        pane.generation += 1;
        let generation = pane.generation;
        let fs = Arc::clone(&pane.fs);
        pane.loading = Some("正在预览…".into());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    fs.read_bytes(&entry.path, 8192).map(|data| FilePreview {
                        path: entry.path,
                        size: entry.size,
                        body: preview_body(data, entry.size),
                    })
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.active_tab().is_some_and(|t| t.id == id)
                    && app.file_ui.popup.is_none()
                    && let Ok(preview) = &result
                    && app
                        .file_pane(side)
                        .is_some_and(|p| p.generation == generation)
                {
                    app.file_ui.popup = Some(Popup::Preview(Box::new(preview.clone())));
                    app.focused_target = FocusedTarget::None;
                }
                let Some(p) = app
                    .tabs
                    .iter_mut()
                    .find(|t| t.id == id)
                    .and_then(WorkspaceTab::files_mut)
                    .map(|b| &mut b.panes[side])
                else {
                    return;
                };
                if p.generation != generation {
                    return;
                }
                p.loading = None;
                match result {
                    Ok(preview) => {
                        p.selected_preview = Some(preview);
                        p.last_error = None;
                    }
                    Err(e) => p.last_error = Some(e.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn vault_retry_keeps_the_tab_and_never_overwrites_manual_input(cx: &mut gpui::TestAppContext) {
        let (view, cx) =
            cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
        let profile = parse_quick_uri("s3://test-bucket?endpoint=https://storage.invalid").unwrap();
        let id = view.update(cx, |app, cx| {
            let id = app.alloc_tab_id();
            app.tabs
                .push(WorkspaceTab::open_remote_profile(id, profile.clone()));
            app.active_tab = Some(0);
            app.file_ui.auth.insert(
                id,
                AuthPrompt {
                    ssh: None,
                    key_picker: None,
                    side: None,
                    profile,
                    auth: SessionAuth::default(),
                    message: "无法访问系统凭据".into(),
                    confirm_key: false,
                    remember: true,
                    vault_unavailable: true,
                },
            );
            app.restore_auth_focus();
            cx.notify();
            id
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("file-auth-retry-vault").is_some());
        view.update(cx, |app, cx| {
            app.auth_mut().unwrap().username = "manual".into();
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("file-auth-retry-vault").is_none());
        view.update(cx, |app, cx| {
            app.auth_mut().unwrap().username.clear();
            cx.notify();
        });
        cx.run_until_parked();
        let retry = cx.debug_bounds("file-auth-retry-vault").unwrap();
        cx.simulate_click(retry.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert_eq!(app.tabs.len(), 1);
            assert_eq!(app.active_tab().unwrap().id, id);
            // An empty in-memory vault returns to the built-in S3 login
            // without touching the system Keychain or making a network request.
            assert!(app.file_ui.awaiting_auth(id));
            assert_eq!(app.focused_target(), FocusedTarget::AuthId);
            assert!(!app.file_ui.auth[&id].vault_unavailable);
        });
    }
}

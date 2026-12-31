mod async_ops;
mod connection_order;
use connection_order::ConnectionName;
#[cfg(unix)]
mod control;
mod files;
mod fonts;
#[cfg(all(test, windows))]
pub(crate) fn register_prompt_test_fonts(system: &gpui::TextSystem) -> Vec<String> {
    fonts::register_bundled(system)
}
use crate::file_browser::{FileBrowser, FilePane, LEFT, Navigation, RIGHT};
use files::FileUi;
mod host;
mod icons;
mod management;
mod panes;
mod pointer;
#[cfg(feature = "online")]
mod reign;
mod update;
mod workspace;

use icons::{Icon, dot, hint, icon_button};
use workspace::{Workspace, motion::ButtonMotion};

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, App, Context, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};
use rift_core::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProfileStore, ProtocolError,
    ProtocolKind, RemoteFs, SettingsStore, ShellSession, TerminalCursorStyle, TerminalTarget,
    WindowMaterial, parse_quick_uri,
};
use rift_desktop::{
    DetectedTerminal, SystemTerminalLauncher, TerminalLauncher, build_desktop_registry,
    detect_installed_terminals, launch_profile_in_terminal,
};
use rift_protocols::{LocalFs, ProtocolRegistry};
use rift_terminal::WakeCallback;
use unicode_width::UnicodeWidthChar;

use crate::form::{ConnectionDraft, CustomTerminalDraft};
use crate::session_tab::{TabKind, WorkspaceTab, format_bytes};
use crate::theme::ThemePalette;

#[path = "text_input.rs"]
mod text_input;
use text_input::{EditAction, InputText, TextEditor};

/// Filter selection for the connection sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProtocolFilter {
    #[default]
    All,
    Only(ProtocolKind),
}

impl ProtocolFilter {
    pub const fn as_option(self) -> Option<ProtocolKind> {
        match self {
            Self::All => None,
            Self::Only(kind) => Some(kind),
        }
    }
}

/// Active keyboard input target within the GPUI workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FocusedTarget {
    #[default]
    None,
    ConnectionSearch,
    ReignOrigin,
    ReignPin,
    ReignUser,
    ReignPassword,
    ReignName,
    ReignCode,
    GroupQuery,
    SessionSearch,
    FontSearch,
    TabName,
    TerminalViewport,
    TerminalCommand,
    ProfileName,
    ProfileGroup,
    ProfileTags,
    ProfilePassword,
    ProfileAccessId,
    ProfileToken,
    KeyConfirmation,
    PrivateKeyText,
    PublicKeyText,
    CertificateText,
    HostPickerSearch,
    ProfileHost,
    ProfilePort,
    ProfileUsername,
    ProfileKeyPath,
    ProfileJumpHost,
    ProfileRemotePath,
    ProfileSmbShare,
    ProfileSmbDomain,
    ProfileS3Bucket,
    ProfileS3Region,
    ProfileS3Endpoint,
    ProfileS3Prefix,
    ProfileLocalShell,
    ProfileLocalCwd,
    CustomTermId,
    CustomTermName,
    CustomTermProgram,
    CustomTermBaseArgs,
    CustomTermCwdArgs,
    CustomTermExecArgs,
    FileFilter(usize),
    FileName,
    SendFrom,
    SendTo,
    FileAddress,
    FilePath(usize),
    AuthId,
    AuthSecret,
    AuthToken,
    ForwardName,
    BindHost,
    BindPort,
    TargetHost,
    TargetPort,
}

/// Main `rift` desktop application view built with **GPUI**.
pub struct RiftApp {
    ui: Workspace,
    panes: panes::Panes,
    pointer: pointer::Pointer,
    #[cfg(feature = "online")]
    reign: reign::Panel,
    #[cfg(unix)]
    control: control::LocalControl,
    file_ui: FileUi,
    management: management::Management,
    updates: update::Updates,
    fonts: fonts::Fonts,
    store: ProfileStore,
    settings: SettingsStore,
    vault: rift_desktop::CredentialVault,
    ssh_options: rift_desktop::SshOptions,
    registry: ProtocolRegistry,
    launcher: Arc<dyn TerminalLauncher>,
    detected_terminals: Vec<DetectedTerminal>,
    filter: ProtocolFilter,
    search_query: String,
    quick_uri: String,
    tabs: Vec<WorkspaceTab>,
    active_tab: Option<usize>,
    next_tab_id: u64,
    draft: ConnectionDraft,
    host_form: host::HostForm,
    editing_profile_id: Option<String>,
    show_new_profile_modal: bool,
    custom_term_draft: CustomTerminalDraft,
    focus_handle: FocusHandle,
    focused_target: FocusedTarget,
    text_editor: TextEditor,
    pty_dirty: Arc<AtomicBool>,
    _repaint_task: gpui::Task<()>,
    resolved_terminal_font: String,
    terminal_view_state: std::rc::Rc<std::cell::RefCell<crate::terminal_view::TerminalViewState>>,
    shortcut_capture: Option<String>,
    status_message: String,
}

impl RiftApp {
    /// Creates an application backed by explicit stores and injectable runtime dependencies
    /// (ideal for headless GPUI integration tests).
    pub fn with_dependencies(
        store: ProfileStore,
        mut settings: SettingsStore,
        launcher: Arc<dyn TerminalLauncher>,
        cx: &mut Context<Self>,
    ) -> Self {
        for hint in settings.settings_mut().ssh_hardware.values_mut() {
            rift_desktop::host_hardware::normalize_cache(hint);
        }
        let registry = build_desktop_registry();
        let detected_terminals = Vec::new();
        let pty_dirty = Arc::new(AtomicBool::new(false));
        let focus_handle = cx.focus_handle();
        let available_fonts = fonts::register_bundled(cx.text_system());
        let resolved_terminal_font = resolve_terminal_font_family(
            &settings.settings().embedded_font_family,
            &available_fonts,
        );

        // Background repaint pump for live PTY output (~60fps check, notifies ONLY when dirty).
        let dirty_flag = Arc::clone(&pty_dirty);
        let repaint_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                if dirty_flag.swap(false, Ordering::AcqRel) {
                    let updated = this.update(cx, |_app, cx| {
                        #[cfg(unix)]
                        _app.process_control(cx);
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            }
        });

        let mut app = Self {
            ui: Workspace::default(),
            #[cfg(feature = "online")]
            reign: Default::default(),
            #[cfg(unix)]
            control: Default::default(),
            vault: rift_desktop::CredentialVault::in_memory(),
            ssh_options: Default::default(),
            file_ui: FileUi::default(),
            management: Default::default(),
            updates: update::Updates::new(),
            store,
            settings,
            registry,
            launcher,
            detected_terminals,
            filter: ProtocolFilter::All,
            search_query: String::new(),
            quick_uri: String::new(),
            tabs: Vec::new(),
            active_tab: None,
            next_tab_id: 1,
            draft: ConnectionDraft::default(),
            host_form: Default::default(),
            editing_profile_id: None,
            show_new_profile_modal: false,
            custom_term_draft: CustomTerminalDraft::ghostty_example(),
            focus_handle,
            focused_target: FocusedTarget::ConnectionSearch,
            text_editor: TextEditor::default(),
            pty_dirty,
            _repaint_task: repaint_task,
            resolved_terminal_font,
            panes: Default::default(),
            pointer: Default::default(),
            terminal_view_state: std::rc::Rc::new(std::cell::RefCell::new(
                crate::terminal_view::TerminalViewState::with_fonts(&available_fonts),
            )),
            shortcut_capture: None,
            status_message: "就绪".to_string(),
            fonts: fonts::Fonts::new(available_fonts),
        };
        app.restore_fonts(cx);
        app
    }

    /// Creates an in-memory workspace.
    pub fn new(store: ProfileStore, cx: &mut Context<Self>) -> Self {
        let settings = SettingsStore::new_in_memory();
        Self::with_dependencies(store, settings, Arc::new(SystemTerminalLauncher), cx)
    }

    /// Loads persisted profiles and settings from platform-standard config/data dirs.
    pub fn load_default(cx: &mut Context<Self>) -> Self {
        let mut startup_note: Option<String> = None;
        let store = match ProfileStore::default_config_path() {
            Some(path) => match ProfileStore::load_or_default(&path) {
                Ok(store) => store,
                Err(err) => {
                    startup_note = Some(format!(
                        "无法读取连接文件 {}：{err}；已载入默认连接",
                        path.display()
                    ));
                    ProfileStore::with_starter_profiles()
                }
            },
            None => ProfileStore::with_starter_profiles(),
        };

        let settings = SettingsStore::load_default();

        let mut app =
            Self::with_dependencies(store, settings, Arc::new(SystemTerminalLauncher), cx);
        app.vault = rift_desktop::CredentialVault::system();
        app.management.public_key_dir =
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|home| PathBuf::from(home).join(".ssh"));
        #[cfg(unix)]
        app.restore_control();
        #[cfg(feature = "online")]
        if app.settings.settings().reign_authorized {
            app.restore_reign(false, cx);
        }
        app.ui.unified_titlebar = cfg!(target_os = "macos");
        app.set_windows_caption(cfg!(windows));
        app.schedule_update_checks(cx);
        app.sync_motion_preference(cx);
        if let Some(note) = startup_note {
            app.status_message = note;
        }
        app
    }

    /// Select the Windows non-client controls when the host supplies a
    /// transparent native title bar without AppKit traffic lights.
    pub fn set_windows_caption(&mut self, enabled: bool) {
        self.ui.windows_caption = enabled;
        if enabled {
            self.ui.unified_titlebar = false;
        }
    }
    pub fn set_ssh_options(&mut self, options: rift_desktop::SshOptions) {
        self.ssh_options = options;
    }
    pub fn store(&self) -> &ProfileStore {
        &self.store
    }

    pub fn settings(&self) -> &SettingsStore {
        &self.settings
    }

    pub fn detected_terminals(&self) -> &[DetectedTerminal] {
        &self.detected_terminals
    }

    pub fn tabs(&self) -> &[WorkspaceTab] {
        &self.tabs
    }

    pub fn active_tab(&self) -> Option<&WorkspaceTab> {
        self.active_tab.and_then(|idx| self.tabs.get(idx))
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut WorkspaceTab> {
        self.active_tab.and_then(|idx| self.tabs.get_mut(idx))
    }

    pub fn status_message(&self) -> &str {
        &self.status_message
    }

    pub fn is_dark_mode(&self) -> bool {
        self.settings.settings().dark_mode
    }

    pub fn filter(&self) -> ProtocolFilter {
        self.filter
    }

    pub fn focused_target(&self) -> FocusedTarget {
        self.focused_target
    }

    pub fn set_focused_target(&mut self, target: FocusedTarget) {
        self.focused_target = target;
    }

    pub fn is_new_profile_modal_open(&self) -> bool {
        self.show_new_profile_modal
    }

    pub fn draft_mut(&mut self) -> &mut ConnectionDraft {
        &mut self.draft
    }

    pub fn custom_term_draft_mut(&mut self) -> &mut CustomTerminalDraft {
        &mut self.custom_term_draft
    }

    pub fn set_filter(&mut self, filter: ProtocolFilter) {
        self.filter = filter;
        self.reset_library_cursor();
    }

    pub fn set_search_query(&mut self, query: impl Into<String>) {
        self.search_query = query.into();
        self.reset_library_cursor();
    }

    pub fn set_quick_uri(&mut self, uri: impl Into<String>) {
        self.quick_uri = uri.into();
    }

    pub fn toggle_theme(&mut self) {
        let next = !self.settings.settings().dark_mode;
        self.settings.settings_mut().dark_mode = next;
        self.persist_settings();
    }

    pub fn set_default_terminal(&mut self, target: TerminalTarget) {
        match self.settings.set_default_terminal(target.clone()) {
            Ok(()) => {
                self.status_message = match &target {
                    TerminalTarget::Embedded => "默认终端已设为内置终端".to_string(),
                    TerminalTarget::External { terminal_id } => {
                        let label = self
                            .settings
                            .settings()
                            .find_terminal(terminal_id)
                            .map(|t| t.name)
                            .unwrap_or_else(|| terminal_id.clone());
                        format!("默认终端已设为「{label}」")
                    }
                };
                self.persist_settings();
            }
            Err(err) => {
                self.status_message = err.to_string();
            }
        }
    }

    pub fn save_custom_terminal_draft(&mut self) -> bool {
        match self.custom_term_draft.build_terminal() {
            Ok(term) => {
                let name = term.name.clone();
                let id = term.id.clone();
                match self.settings.upsert_custom_terminal(term) {
                    Ok(()) => {
                        self.custom_term_draft = CustomTerminalDraft::ghostty_example();
                        self.refresh_detected_terminals();
                        self.status_message = format!("已保存自定义终端「{name}」（{id}）");
                        self.persist_settings();
                        true
                    }
                    Err(err) => {
                        self.custom_term_draft.error = Some(err.to_string());
                        false
                    }
                }
            }
            Err(err) => {
                self.custom_term_draft.error = Some(err.to_string());
                false
            }
        }
    }

    pub fn remove_custom_terminal(&mut self, id: &str) {
        match self.settings.remove_custom_terminal(id) {
            Ok(removed) => {
                self.refresh_detected_terminals();
                self.status_message = format!("已移除自定义终端「{}」", removed.name);
                self.persist_settings();
            }
            Err(err) => {
                self.status_message = err.to_string();
            }
        }
    }

    pub fn refresh_detected_terminals(&mut self) {
        self.detected_terminals =
            detect_installed_terminals(&self.settings.settings().all_terminals());
    }

    pub fn open_new_profile_modal(&mut self, protocol: Option<ProtocolKind>) {
        self.editing_profile_id = None;
        self.draft = ConnectionDraft::for_protocol(
            protocol
                .or_else(|| self.filter.as_option())
                .filter(|p| *p != ProtocolKind::Sftp)
                .unwrap_or(ProtocolKind::Ssh),
        );
        if protocol.is_none() && self.active_tab.is_none() {
            self.draft.group = self
                .ui
                .groups
                .selected_name()
                .unwrap_or_default()
                .to_owned();
        }
        self.begin_profile_form();
    }

    /// Opens the saved connection in the same form used to create connections.
    pub fn open_edit_profile(&mut self, id: &str) {
        let Some(profile) = self.store.get(id) else {
            self.status_message = format!("连接“{id}”已不存在");
            return;
        };
        self.draft = ConnectionDraft::from_profile(profile);
        self.editing_profile_id = Some(profile.id.clone());
        self.begin_profile_form();
    }

    fn duplicate_profile(&mut self, id: &str) {
        let Some(profile) = self.store.get(id) else {
            return;
        };
        let mut draft = ConnectionDraft::from_profile(profile);
        let base = format!("{} 副本", profile.display_name());
        draft.name = base.clone();
        let mut n = 2;
        while self.store.profiles().iter().any(|p| p.name == draft.name) {
            draft.name = format!("{base} {n}");
            n += 1;
        }
        self.editing_profile_id = None;
        self.draft = draft;
        self.begin_profile_form();
        self.host_form.copy_of = Some(id.to_owned());
        self.host_form.copy_credentials = self.draft.protocol != ProtocolKind::LocalTerminal;
        self.focused_target = FocusedTarget::ProfileName;
        self.sync_text_editor();
        self.text_editor.select_all();
    }

    pub fn is_editing_profile(&self) -> bool {
        self.editing_profile_id.is_some()
    }

    pub fn close_new_profile_modal(&mut self) {
        self.hide_credential();
        self.text_editor.clear_secret();
        if self.restore_parent_form() {
            return;
        }
        self.show_new_profile_modal = false;
        self.editing_profile_id = None;
        self.host_form = Default::default();
        self.restore_workspace_focus();
    }

    fn pending_profile(&self) -> Result<ConnectionProfile, rift_core::CoreError> {
        self.store.validate_group_selection(&self.draft.group)?;
        match self.editing_profile_id.as_deref() {
            Some(id) => match self.store.get(id) {
                Some(original) => self.draft.build_updated_profile(original, &self.store),
                None => Err(rift_core::CoreError::ProfileNotFound(id.to_string())),
            },
            None => match self
                .host_form
                .copy_of
                .as_deref()
                .and_then(|id| self.store.get(id))
            {
                Some(source) => self.draft.build_copy(source, &self.store),
                None => self.draft.build_profile(&self.store),
            },
        }
    }

    pub fn save_new_profile(&mut self) -> bool {
        match self.pending_profile() {
            Ok(profile) => {
                let name = profile.name.clone();
                let retired = self
                    .editing_profile_id
                    .as_deref()
                    .and_then(|id| self.store.get(id))
                    .filter(|old| {
                        rift_desktop::LoginKey::for_profile(old)
                            != rift_desktop::LoginKey::for_profile(&profile)
                    })
                    .cloned();
                let updated = profile.clone();
                // Keep the form and current in-memory store intact when persistence fails.
                let mut next_store = self.store.clone();
                let result = if self.is_editing_profile() {
                    next_store.upsert(profile)
                } else {
                    next_store.add(profile)
                }
                .and_then(|()| {
                    if updated.kind() == ProtocolKind::Ssh {
                        next_store.ssh_gateways(&updated)?;
                    }
                    next_store.save()
                });
                match result {
                    Ok(()) => {
                        if let Some(original) = self
                            .editing_profile_id
                            .as_deref()
                            .and_then(|id| self.store.get(id))
                        {
                            // A failed attempt keeps a snapshot in its tab. Retry
                            // must use the saved edits, never the stale endpoint.
                            for tab in &mut self.tabs {
                                if let TabKind::RemoteProfile {
                                    profile,
                                    probe_report,
                                    last_error,
                                    browser,
                                } = &mut tab.kind
                                    && profile.id == original.id
                                    && profile.config == original.config
                                    && updated.kind().supports_filesystem()
                                {
                                    tab.operation_id += 1;
                                    tab.title = updated.name.clone();
                                    tab.source_profile = Some(updated.clone());
                                    *profile = updated.clone();
                                    *probe_report = None;
                                    *last_error = None;
                                    if let Some(browser) = browser {
                                        browser.panes[RIGHT].loading = None;
                                        tab.loading = browser.panes[LEFT].loading.clone();
                                    }
                                    self.file_ui.reset_auth(tab.id);
                                }
                            }
                        }
                        self.store = next_store;
                        if let Some(old) = retired {
                            self.management.cleanup.push(old);
                        }
                        if self.prune_system_hints() {
                            self.persist_settings();
                        }
                        self.profile_saved(&updated);
                        self.draft.error = None;
                        self.close_new_profile_modal();
                        if self.show_new_profile_modal {
                            self.draft.error = None;
                            self.draft.jump_host.clear();
                            self.draft.jump_profile_id = Some(updated.id);
                        }
                        self.status_message = format!("已保存连接“{name}”");
                        true
                    }
                    Err(err) => {
                        self.draft.error = Some(err.to_string());
                        false
                    }
                }
            }
            Err(err) => {
                self.draft.error = Some(err.to_string());
                false
            }
        }
    }

    pub fn delete_profile(&mut self, id: &str) {
        let mut next = self.store.clone();
        match next.remove(id).and_then(|removed| {
            next.save()?;
            Ok(removed)
        }) {
            Ok(removed) => {
                self.store = next;
                let prefs = self.settings.settings_mut();
                let n = prefs.recent_profiles.len();
                prefs.recent_profiles.retain(|saved| saved != id);
                let changed = prefs.pinned_profiles.remove(id) || n != prefs.recent_profiles.len();
                if self.prune_system_hints() || changed {
                    self.persist_settings();
                }
                self.reset_library_cursor();
                self.status_message = format!("已删除连接「{}」", removed.name);
                self.management.cleanup.push(removed);
            }
            Err(e) => self.status_message = format!("删除失败，{e}"),
        }
    }

    fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    fn make_wake(&self) -> WakeCallback {
        let dirty = Arc::clone(&self.pty_dirty);
        Arc::new(move || {
            dirty.store(true, Ordering::Release);
        })
    }

    /// Opens shell connections inside the workspace. Legacy external-terminal defaults and
    /// per-profile overrides remain readable for compatibility but never change this behavior.
    /// Storage connections use the configured filesystem provider.
    pub fn open_profile(&mut self, profile: ConnectionProfile) {
        if let Err(err) = profile.validate() {
            self.status_message = format!("连接配置无效：{err}");
            return;
        }
        match &profile.config {
            ConnectionConfig::LocalTerminal(_) | ConnectionConfig::Ssh(_) => {
                self.open_embedded_profile(profile);
            }
            ConnectionConfig::Sftp(_) | ConnectionConfig::Smb(_) | ConnectionConfig::S3(_) => {
                if self.reuse_storage_tab(&profile) {
                    if self.active_tab().is_some_and(|t| {
                        t.files().is_some_and(|b| b.active == RIGHT) && self.can_retry_storage(t.id)
                    }) {
                        self.retry_active_remote_profile();
                    }
                    return;
                }
                self.storage_destination(profile);
                self.retry_active_remote_profile();
            }
        }
    }

    /// A local PTY or an in-process SSH channel backs the same terminal surface.
    pub fn open_embedded_profile(&mut self, profile: ConnectionProfile) {
        if let Err(err) = profile.validate() {
            self.status_message = format!("连接配置无效：{err}");
            return;
        }
        let config = match &profile.config {
            ConnectionConfig::LocalTerminal(config) => config.clone(),
            ConnectionConfig::Ssh(_) => LocalTerminalConfig::default(),
            _ => return,
        };
        let id = self.alloc_tab_id();
        let ssh = if profile.kind() == ProtocolKind::Ssh {
            match rift_desktop::SshLink::from_store(
                profile.clone(),
                &self.store,
                self.vault.clone(),
                self.ssh_options.clone(),
                self.make_wake(),
            ) {
                Ok(s) => Some(Arc::new(s)),
                Err(e) => {
                    self.status_message = e;
                    return;
                }
            }
        } else {
            None
        };
        match WorkspaceTab::open_shell(
            id,
            profile.name.clone(),
            config,
            Some(self.make_wake()),
            ssh,
            self.initial_terminal_size(),
        ) {
            Ok(mut tab) => {
                self.remember_profile(&profile);
                self.status_message = format!("已打开 {}", profile.endpoint_summary());
                tab.source_profile = Some(profile);
                self.tabs.push(tab);
                self.active_tab = Some(self.tabs.len() - 1);
                self.reconcile_focus_for_active_tab();
            }
            Err(err) => self.status_message = format!("打开终端失败：{err}"),
        }
    }

    /// Always opens a local terminal inside an embedded GPUI tab (regardless of external default).
    pub fn open_embedded_local_terminal(&mut self, title: String, cfg: LocalTerminalConfig) {
        let id = self.alloc_tab_id();
        match WorkspaceTab::open_shell(
            id,
            title.clone(),
            cfg,
            Some(self.make_wake()),
            None,
            self.initial_terminal_size(),
        ) {
            Ok(tab) => {
                self.tabs.push(tab);
                self.active_tab = Some(self.tabs.len() - 1);
                self.focused_target = FocusedTarget::TerminalViewport;
                self.status_message = format!("已打开本地终端「{title}」");
            }
            Err(err) => {
                self.status_message = format!("打开终端失败：{err}");
            }
        }
    }

    /// Legacy launch preferences never redirect SSH to an external program.
    pub fn launch_in_external_terminal(&mut self, profile: &ConnectionProfile, terminal_id: &str) {
        if profile.kind() == ProtocolKind::Ssh {
            self.open_embedded_profile(profile.clone());
            return;
        }
        let Some(terminal) = self.settings.settings().find_terminal(terminal_id) else {
            self.status_message = format!("尚未配置外部终端「{terminal_id}」");
            return;
        };
        match launch_profile_in_terminal(profile, &terminal, self.launcher.as_ref()) {
            Ok(spec) => {
                self.status_message = format!(
                    "已将「{}」交给 {}：{}",
                    profile.name,
                    terminal.name,
                    spec.display_command()
                );
            }
            Err(err) => {
                self.status_message = format!("启动 {} 失败：{err}", terminal.name);
            }
        }
    }

    pub fn open_quick_uri(&mut self) {
        let raw = self.quick_uri.trim().to_string();
        if raw.is_empty() {
            self.status_message =
                "输入连接地址，例如 ssh://user@host、smb://host/share、s3://bucket 或 local://"
                    .to_string();
            return;
        }
        match parse_quick_uri(&raw) {
            Ok(profile) => {
                self.quick_uri.clear();
                self.open_profile(profile);
            }
            Err(err) => {
                self.status_message = err.to_string();
            }
        }
    }

    pub fn open_local_files_tab(&mut self, fs: LocalFs) {
        let root = fs.root_path();
        if let Some(index) = self.transfer_index() {
            self.select_tab(index);
            let browser = self.tabs[index].files_mut().unwrap();
            if browser.panes[LEFT].choose_server
                || browser.panes[LEFT].current_path != root
                || browser.panes[LEFT].profile.is_some()
            {
                let mut pane = FilePane::local(fs);
                pane.generation = browser.panes[LEFT].generation + 1;
                pane.load();
                browser.panes[LEFT] = pane;
            }
            browser.active = LEFT;
        } else {
            let id = self.alloc_tab_id();
            self.tabs.push(WorkspaceTab::open_local_files(id, fs));
            self.active_tab = Some(self.tabs.len() - 1);
        }
        self.reconcile_focus_for_active_tab();
        self.status_message = format!("正在浏览本地目录 {root}");
    }

    pub fn open_terminals_manager_tab(&mut self) {
        if let Some(idx) = self
            .tabs
            .iter()
            .position(|t| matches!(t.kind, TabKind::TerminalsManager))
        {
            self.active_tab = Some(idx);
            self.reconcile_focus_for_active_tab();
            return;
        }
        let id = self.alloc_tab_id();
        self.tabs.push(WorkspaceTab::open_terminals_manager(id));
        self.active_tab = Some(self.tabs.len() - 1);
        self.reconcile_focus_for_active_tab();
        self.status_message = "管理内置终端显示设置".to_string();
    }

    /// Retries connecting an active `RemoteProfile` tab (SFTP/SMB/S3) and upgrades it IN PLACE
    /// to a live `FileBrowser` tab on success instead of spawning a duplicate tab.
    pub fn retry_active_remote_profile(&mut self) -> bool {
        let Some(idx) = self.active_tab else {
            return false;
        };
        let Some(profile) = self.tabs.get(idx).and_then(|tab| match &tab.kind {
            TabKind::RemoteProfile { profile, .. } => Some(profile.clone()),
            _ => None,
        }) else {
            return false;
        };

        if !profile.kind().supports_filesystem() {
            self.open_profile(profile);
            return true;
        }

        match self.registry.open_remote_fs(&profile) {
            Ok(remote_fs) => {
                let endpoint = profile.endpoint_summary();
                self.remember_profile(&profile);
                let mut pane = FilePane::new(Arc::from(remote_fs), Some(profile));
                pane.load();
                self.tabs[idx].attach_storage(pane);
                self.reconcile_focus_for_active_tab();
                self.status_message = format!("已连接 {endpoint}");
                true
            }
            Err(err) => {
                if let TabKind::RemoteProfile { last_error, .. } = &mut self.tabs[idx].kind {
                    *last_error = Some(err.to_string());
                }
                self.status_message = format!("连接失败，{err}");
                false
            }
        }
    }

    pub fn close_tab(&mut self, idx: usize) {
        drop(self.remove_tab(idx));
    }

    fn remove_tab(&mut self, idx: usize) -> Option<WorkspaceTab> {
        if idx >= self.tabs.len() {
            return None;
        }
        let adjacent = if self.active_tab == Some(idx) {
            self.adjacent_session(idx)
        } else {
            None
        };
        let mut removed = self.tabs.remove(idx);
        let neighbor = self.panes.closed(removed.id);
        self.file_ui.close_tab_transfers(&mut removed);
        self.file_ui.forget(removed.id);
        let picker = if let TabKind::NewSession { previous } = removed.kind {
            self.clear_session_search();
            Some(previous)
        } else {
            None
        };
        let return_tab = self.ui.return_tabs.remove(&removed.id);
        // Closing a background tab should neither consume another session's
        // origin nor leave a dangling reference in a nested chain.
        self.ui.return_tabs.retain(|id, parent| {
            if *parent != removed.id {
                return true;
            }
            if let Some(previous) = return_tab.filter(|p| p != id) {
                *parent = previous;
                return true;
            }
            false
        });
        self.active_tab = match self.active_tab {
            _ if self.tabs.is_empty() => None,
            Some(active) if active == idx && picker.is_some() => self
                .tabs
                .iter()
                .position(|t| Some(t.id) == picker.flatten()),
            Some(active) if active == idx => neighbor
                .or(return_tab)
                .or(adjacent)
                .and_then(|id| self.tabs.iter().position(|tab| tab.id == id))
                .or_else(|| Some(idx.min(self.tabs.len() - 1))),
            Some(active) if active > idx => Some(active - 1),
            active => active,
        };
        self.reconcile_focus_for_active_tab();
        if picker.is_some() {
            if let Some(id) = self.ui.resume_command.take()
                && self.active_tab().is_some_and(|tab| tab.id == id)
            {
                self.focused_target = FocusedTarget::TerminalCommand;
            }
        } else {
            self.status_message = format!("已关闭「{}」", removed.display_title());
        }
        Some(removed)
    }

    pub fn select_tab(&mut self, idx: usize) {
        if idx < self.tabs.len() {
            self.hide_credential();
            if self.active_tab != Some(idx) {
                self.status_message.clear();
            }
            self.active_tab = Some(idx);
            self.restore_workspace_focus();
            self.restore_auth_focus();
        }
    }

    fn reconcile_focus_for_active_tab(&mut self) {
        if self.show_new_profile_modal {
            return;
        }
        let next = match self.active_tab().map(|t| &t.kind) {
            None if self.showing_reign() => FocusedTarget::None,
            None => FocusedTarget::ConnectionSearch,
            Some(TabKind::NewSession { .. }) => FocusedTarget::SessionSearch,
            Some(TabKind::LocalTerminal { .. }) => FocusedTarget::TerminalViewport,
            _ => FocusedTarget::None,
        };
        self.set_focused_target(next);
    }

    pub fn run_active_probe(&mut self) {
        if let Some(profile) = self.active_tab().and_then(|tab| tab.source_profile.clone())
            && profile.kind() == ProtocolKind::Ssh
        {
            self.status_message =
                match rift_protocols::probe_connection(&profile, Duration::from_secs(2)) {
                    Ok(report) => report.detail,
                    Err(err) => err.to_string(),
                };
            return;
        }
        if let Some(tab) = self.active_tab_mut() {
            tab.run_probe();
            if let TabKind::RemoteProfile {
                probe_report: Some(report),
                ..
            } = &tab.kind
            {
                self.status_message = report.detail.clone();
            } else if let TabKind::RemoteProfile {
                last_error: Some(err),
                ..
            } = &tab.kind
            {
                self.status_message = err.clone();
            }
        }
    }

    pub fn send_active_terminal_command(&mut self, cmd: Option<String>) {
        if let Some(tab) = self.active_tab_mut() {
            if let Some(text) = cmd
                && let TabKind::LocalTerminal { command_input, .. } = &mut tab.kind
            {
                *command_input = text;
            }
            if let Err(err) = tab.send_terminal_command() {
                self.status_message = format!("写入终端失败：{err}");
            }
        }
    }

    fn persist_settings(&mut self) {
        if let Err(err) = self.settings.save() {
            self.status_message = format!("已在内存中更新，但保存设置失败：{err}");
        }
    }

    fn cycle_form_focus(&mut self, reverse: bool) -> bool {
        let modal_fields: &[FocusedTarget] = if self.show_new_profile_modal {
            match self.draft.protocol {
                ProtocolKind::LocalTerminal => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileTags,
                    FocusedTarget::ProfileLocalShell,
                    FocusedTarget::ProfileLocalCwd,
                ],
                ProtocolKind::Ssh if self.host_form.key_text.is_some() => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::PrivateKeyText,
                    FocusedTarget::PublicKeyText,
                    FocusedTarget::CertificateText,
                    FocusedTarget::ProfilePassword,
                ],
                ProtocolKind::Ssh if self.host_form.creating_key => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfilePassword,
                    FocusedTarget::KeyConfirmation,
                ],
                ProtocolKind::S3 if self.host_form.identity.is_some() => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileAccessId,
                    FocusedTarget::ProfilePassword,
                    FocusedTarget::ProfileToken,
                ],
                ProtocolKind::Smb if self.host_form.identity.is_some() => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileUsername,
                    FocusedTarget::ProfilePassword,
                ],
                ProtocolKind::Ssh if self.host_form.identity.is_some() => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileUsername,
                    FocusedTarget::ProfilePassword,
                    FocusedTarget::ProfileKeyPath,
                ],
                ProtocolKind::Ssh => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileTags,
                    FocusedTarget::ProfileHost,
                    FocusedTarget::ProfilePort,
                    FocusedTarget::ProfileUsername,
                    FocusedTarget::ProfilePassword,
                    FocusedTarget::ProfileKeyPath,
                    FocusedTarget::ProfileJumpHost,
                ],
                ProtocolKind::Sftp => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileTags,
                    FocusedTarget::ProfileHost,
                    FocusedTarget::ProfilePort,
                    FocusedTarget::ProfileUsername,
                    FocusedTarget::ProfileRemotePath,
                    FocusedTarget::ProfileKeyPath,
                    FocusedTarget::ProfilePassword,
                ],
                ProtocolKind::Smb => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileTags,
                    FocusedTarget::ProfileHost,
                    FocusedTarget::ProfilePort,
                    FocusedTarget::ProfileUsername,
                    FocusedTarget::ProfileSmbShare,
                    FocusedTarget::ProfileSmbDomain,
                    FocusedTarget::ProfileRemotePath,
                    FocusedTarget::ProfilePassword,
                ],
                ProtocolKind::S3 => &[
                    FocusedTarget::ProfileName,
                    FocusedTarget::ProfileGroup,
                    FocusedTarget::ProfileTags,
                    FocusedTarget::ProfileS3Bucket,
                    FocusedTarget::ProfileS3Region,
                    FocusedTarget::ProfileS3Endpoint,
                    FocusedTarget::ProfileS3Prefix,
                    FocusedTarget::ProfileAccessId,
                    FocusedTarget::ProfilePassword,
                    FocusedTarget::ProfileToken,
                ],
            }
        } else {
            return false;
        };

        let len = modal_fields.len();
        let next = |pos: usize| {
            if reverse {
                (pos + len - 1) % len
            } else {
                (pos + 1) % len
            }
        };
        let mut i = modal_fields
            .iter()
            .position(|t| *t == self.focused_target)
            .map(next)
            .unwrap_or(if reverse { len - 1 } else { 0 });
        // The selected gateway chip replaces the manual address field.
        if modal_fields[i] == FocusedTarget::ProfileJumpHost && self.draft.jump_profile_id.is_some()
        {
            i = next(i);
        }
        self.focused_target = modal_fields[i];
        self.text_editor
            .reveal_form_field(self.focused_target, &self.host_form.scroll);
        true
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        if self.text_editor.menu.take().is_some() {
            cx.notify();
            if key == "escape" {
                cx.stop_propagation();
                return;
            }
        }
        if let Some(action) = self.shortcut_capture.take() {
            self.capture_shortcut(action, event);
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if (self.show_new_profile_modal
            || matches!(
                self.focused_target,
                FocusedTarget::ConnectionSearch
                    | FocusedTarget::FilePath(_)
                    | FocusedTarget::SessionSearch
                    | FocusedTarget::ReignName
                    | FocusedTarget::ReignOrigin
                    | FocusedTarget::ReignPin
                    | FocusedTarget::ReignUser
                    | FocusedTarget::ReignPassword
                    | FocusedTarget::ReignCode
                    | FocusedTarget::FontSearch
                    | FocusedTarget::HostPickerSearch
                    | FocusedTarget::GroupQuery
                    | FocusedTarget::TabName
            ))
            && self.composing_text()
            && matches!(key, "up" | "down" | "enter" | "escape")
        {
            return;
        }
        if self.show_new_profile_modal
            && (self.host_form.saving || self.host_picker_key(key, window, cx))
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key == "escape" && (self.cancel_file_resize() || self.cancel_marquee(true)) {
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key == "escape"
            && !self.ui.menu_open()
            && (cx.stop_active_drag(window)
                || self.file_ui.picked.is_some()
                || self.cancel_terminal_gesture()
                || (self.focused_target == FocusedTarget::TerminalViewport
                    && self.terminal_view_state.borrow().has_text_selection()))
        {
            self.file_ui.picked = None;
            self.terminal_view_state.borrow_mut().clear_selection();
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if !self.show_new_profile_modal && self.handle_files_key(event, window, cx) {
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if self.handle_workspace_key(event, window, cx) || self.handle_management_key(event, cx) {
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if key == "escape" {
            cx.stop_propagation();
            if self.show_new_profile_modal {
                if !self.dismiss_personal_action() {
                    self.close_new_profile_modal();
                }
                cx.notify();
                return;
            }
            if self.focused_target == FocusedTarget::TerminalViewport
                && let Some(tab) = self.active_tab()
                && matches!(tab.kind, TabKind::LocalTerminal { .. })
            {
                self.write_terminal_input(&[0x1b]);
                cx.notify();
                return;
            }
            self.focused_target = FocusedTarget::None;
            cx.notify();
            return;
        }

        // Direct interactive keyboard forwarding into the live embedded PTY viewport.
        if self.focused_target == FocusedTarget::TerminalViewport
            && !self.show_new_profile_modal
            && let Some(tab) = self.active_tab()
            && let TabKind::LocalTerminal { session, .. } = &tab.kind
        {
            let is_copy =
                (mods.platform || (mods.control && mods.shift)) && key.eq_ignore_ascii_case("c");
            if is_copy {
                let text = self
                    .file_ui
                    .picked
                    .as_ref()
                    .map(|(pick, _)| pick.clipboard_text())
                    .or_else(|| self.terminal_view_state.borrow().clipboard_text(session));
                if let Some(text) = text {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
                cx.stop_propagation();
                return;
            }
            let is_paste =
                (mods.platform || (mods.control && mods.shift)) && key.eq_ignore_ascii_case("v");
            if is_paste {
                self.paste_terminal(cx);
                cx.stop_propagation();
                return;
            }
            // AppKit supplies key_char even for Return ("\n") and Tab ("\t").
            // These keys must reach the PTY encoder; only printable text is
            // committed by the native input handler. Leave active IME
            // composition to the input method before submitting a command.
            let erase = matches!(key, "backspace" | "delete");
            if (erase || matches!(key, "enter" | "tab")) && !self.terminal_preedit().is_empty() {
                return;
            }
            if erase && !mods.platform && !mods.control && !mods.alt && !mods.shift {
                let view = self.terminal_view_state.borrow();
                if view.is_selecting() || self.file_ui.picked.is_some() {
                    cx.stop_propagation();
                    return;
                }
                if view.has_text_selection() {
                    let keys = view.selection_edit_keys(tab.id, &session.snapshot(), &[]);
                    drop(view);
                    // Never fall through to deleting a character at the live
                    // cursor when the user has selected history or file links.
                    if let Some(keys) = keys {
                        self.write_terminal_input(&keys);
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
            }
            let native_text = !erase
                && !mods.control
                && !mods.platform
                && (key == "space"
                    || key.chars().count() == 1
                    || event
                        .keystroke
                        .key_char
                        .as_deref()
                        .is_some_and(|text| text.chars().all(|c| !c.is_control())));
            if !native_text {
                let application_cursor =
                    matches!(key, "up" | "down" | "left" | "right" | "home" | "end")
                        && session.snapshot().application_cursor;
                if let Some(bytes) = key_event_to_pty_bytes(event, application_cursor) {
                    self.write_terminal_input(&bytes);
                    cx.notify();
                    cx.stop_propagation();
                }
            }
            return;
        }

        if key == "tab"
            && !mods.control
            && !mods.platform
            && !mods.alt
            && self.cycle_form_focus(mods.shift)
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }

        if self.focused_target == FocusedTarget::None {
            return;
        }

        // The private key editor accepts literal newlines.
        if key == "enter" && !self.focused_target.key_area() {
            cx.stop_propagation();
            match self.focused_target {
                FocusedTarget::TerminalCommand => self.send_active_terminal_command(None),
                FocusedTarget::ProfileName
                | FocusedTarget::ProfileGroup
                | FocusedTarget::ProfileTags
                | FocusedTarget::ProfilePassword
                | FocusedTarget::ProfileAccessId
                | FocusedTarget::ProfileToken
                | FocusedTarget::KeyConfirmation
                | FocusedTarget::ProfileHost
                | FocusedTarget::ProfilePort
                | FocusedTarget::ProfileUsername
                | FocusedTarget::ProfileKeyPath
                | FocusedTarget::ProfileJumpHost
                | FocusedTarget::ProfileRemotePath
                | FocusedTarget::ProfileSmbShare
                | FocusedTarget::ProfileSmbDomain
                | FocusedTarget::ProfileS3Bucket
                | FocusedTarget::ProfileS3Region
                | FocusedTarget::ProfileS3Endpoint
                | FocusedTarget::ProfileS3Prefix
                | FocusedTarget::ProfileLocalShell
                | FocusedTarget::ProfileLocalCwd => {
                    self.submit_profile(cx);
                }
                FocusedTarget::CustomTermId
                | FocusedTarget::CustomTermName
                | FocusedTarget::CustomTermProgram
                | FocusedTarget::CustomTermBaseArgs
                | FocusedTarget::CustomTermCwdArgs
                | FocusedTarget::CustomTermExecArgs => {
                    self.save_custom_terminal_draft();
                }
                _ => {}
            }
            cx.notify();
            return;
        }

        if self.edit_text_key(event, window, cx) {
            cx.stop_propagation();
        }
        // Printable text is inserted by EntityInputHandler so native IME composition
        // and ordinary key input share one insertion path.
    }

    fn focused_string_mut(&mut self) -> Option<&mut String> {
        match self.focused_target {
            FocusedTarget::SessionSearch | FocusedTarget::TabName => self.workspace_input(),
            FocusedTarget::ConnectionSearch if self.showing_credentials() => {
                Some(&mut self.management.credential_query)
            }
            #[cfg(feature = "online")]
            FocusedTarget::ReignOrigin => Some(&mut self.reign.origin),
            #[cfg(feature = "online")]
            FocusedTarget::ReignPin => Some(&mut self.reign.pin),
            #[cfg(feature = "online")]
            FocusedTarget::ReignUser => Some(&mut self.reign.username),
            #[cfg(feature = "online")]
            FocusedTarget::ReignPassword => Some(&mut self.reign.password),
            #[cfg(feature = "online")]
            FocusedTarget::ReignName => Some(&mut self.reign.name),
            #[cfg(feature = "online")]
            FocusedTarget::ReignCode => Some(&mut self.reign.code),
            #[cfg(not(feature = "online"))]
            FocusedTarget::ReignOrigin
            | FocusedTarget::ReignName
            | FocusedTarget::ReignCode
            | FocusedTarget::ReignPin
            | FocusedTarget::ReignUser
            | FocusedTarget::ReignPassword => None,
            FocusedTarget::ConnectionSearch => Some(&mut self.search_query),
            FocusedTarget::GroupQuery => Some(&mut self.ui.groups.input),
            FocusedTarget::FontSearch => Some(&mut self.fonts.query),
            FocusedTarget::TerminalCommand => {
                if let Some(TabKind::LocalTerminal { command_input, .. }) =
                    self.active_tab_mut().map(|t| &mut t.kind)
                {
                    Some(command_input)
                } else {
                    None
                }
            }
            FocusedTarget::ProfileName => Some(&mut self.draft.name),
            FocusedTarget::ProfileGroup => Some(&mut self.draft.group),
            FocusedTarget::ProfileTags => Some(&mut self.draft.tags),
            FocusedTarget::PrivateKeyText => Some(&mut self.host_form.key_text.as_mut()?.private),
            FocusedTarget::PublicKeyText => Some(&mut self.host_form.key_text.as_mut()?.public),
            FocusedTarget::CertificateText => {
                Some(&mut self.host_form.key_text.as_mut()?.certificate)
            }
            FocusedTarget::ProfilePassword => Some(&mut self.host_form.secret),
            FocusedTarget::ProfileAccessId => Some(&mut self.host_form.access_id),
            FocusedTarget::ProfileToken => Some(&mut self.host_form.token),
            FocusedTarget::KeyConfirmation => Some(&mut self.host_form.confirm),
            FocusedTarget::HostPickerSearch => Some(&mut self.host_form.search),
            FocusedTarget::ProfileHost => Some(&mut self.draft.host),
            FocusedTarget::ProfilePort => Some(&mut self.draft.port),
            FocusedTarget::ProfileUsername => Some(&mut self.draft.username),
            FocusedTarget::ProfileKeyPath => Some(&mut self.draft.key_path),
            FocusedTarget::ProfileJumpHost => Some(&mut self.draft.jump_host),
            FocusedTarget::ProfileRemotePath => Some(&mut self.draft.remote_path),
            FocusedTarget::ProfileSmbShare => Some(&mut self.draft.smb_share),
            FocusedTarget::ProfileSmbDomain => Some(&mut self.draft.smb_domain),
            FocusedTarget::ProfileS3Bucket => Some(&mut self.draft.s3_bucket),
            FocusedTarget::ProfileS3Region => Some(&mut self.draft.s3_region),
            FocusedTarget::ProfileS3Endpoint => Some(&mut self.draft.s3_endpoint),
            FocusedTarget::ProfileS3Prefix => Some(&mut self.draft.s3_prefix),
            FocusedTarget::ProfileLocalShell => Some(&mut self.draft.local_shell),
            FocusedTarget::ProfileLocalCwd => Some(&mut self.draft.local_working_dir),
            FocusedTarget::CustomTermId => Some(&mut self.custom_term_draft.id),
            FocusedTarget::CustomTermName => Some(&mut self.custom_term_draft.name),
            FocusedTarget::CustomTermProgram => Some(&mut self.custom_term_draft.program),
            FocusedTarget::CustomTermBaseArgs => Some(&mut self.custom_term_draft.base_args),
            FocusedTarget::CustomTermCwdArgs => Some(&mut self.custom_term_draft.working_dir_args),
            FocusedTarget::CustomTermExecArgs => Some(&mut self.custom_term_draft.exec_args),
            FocusedTarget::ForwardName
            | FocusedTarget::BindHost
            | FocusedTarget::BindPort
            | FocusedTarget::TargetHost
            | FocusedTarget::TargetPort => self.management.field_mut(self.focused_target),
            FocusedTarget::None | FocusedTarget::TerminalViewport => None,
            _ => self.file_text_mut(),
        }
    }

    /// Renders a single-line text input sized for a horizontal `flex_row()` container.
    fn render_row_input_box(
        &self,
        id: &'static str,
        target: FocusedTarget,
        value: &str,
        placeholder: &str,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_input_box_inner(id, target, value, placeholder, true, palette, cx)
    }

    /// Renders a single-line text input sized for a vertical `flex_col()` container (`w_full()`,
    /// without `.flex_1()` so it never stretches vertically or collapses to zero height).
    fn render_col_input_box(
        &self,
        id: &'static str,
        target: FocusedTarget,
        value: &str,
        placeholder: &str,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.render_input_box_inner(id, target, value, placeholder, false, palette, cx)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_input_box_inner(
        &self,
        id: &'static str,
        target: FocusedTarget,
        value: &str,
        placeholder: &str,
        in_row: bool,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let is_focused = self.focused_target == target;
        let placeholder =
            if target == FocusedTarget::ProfilePassword && !self.host_form.creating_key {
                self.host_form
                    .selected
                    .as_ref()
                    .map_or(placeholder, |identity| identity.name.as_str())
            } else {
                placeholder
            };

        let label = if self.host_form.creating_key {
            match target {
                FocusedTarget::ProfileName => Some("密钥名称"),
                FocusedTarget::ProfilePassword if self.host_form.key_text.is_some() => {
                    Some("原口令（可选）")
                }
                FocusedTarget::ProfilePassword => Some("保护口令（可选）"),
                FocusedTarget::KeyConfirmation => Some("确认口令（可选）"),
                _ => text_input::field_label(target),
            }
        } else if self.host_form.identity.is_some() && target == FocusedTarget::ProfileName {
            Some("凭据名称")
        } else if self.draft.protocol == ProtocolKind::S3
            && target == FocusedTarget::ProfilePassword
        {
            Some("访问密钥")
        } else if self.draft.protocol == ProtocolKind::Sftp
            && target == FocusedTarget::ProfilePassword
            && !self.draft.key_path.trim().is_empty()
        {
            Some("私钥口令")
        } else {
            text_input::field_label(target)
        };
        let base = div().id(id).debug_selector(move || id.to_string());
        let sized = if in_row && label.is_none() {
            base.flex_1().min_w(px(0.0))
        } else {
            base.w_full().flex_shrink_0()
        };

        let inline = matches!(
            target,
            FocusedTarget::ConnectionSearch
                | FocusedTarget::TerminalCommand
                | FocusedTarget::FileFilter(_)
                | FocusedTarget::FilePath(_)
                | FocusedTarget::SessionSearch
                | FocusedTarget::FontSearch
                | FocusedTarget::TabName
        );
        let field = if inline {
            sized
        } else {
            sized
                .px(px(10.))
                .py(px(6.))
                .rounded(px(7.))
                .bg(palette.bg_input)
                .border_1()
                .border_color(if is_focused {
                    palette.border_focus
                } else {
                    palette.border
                })
        };
        let input = field
            .overflow_x_hidden()
            .whitespace_nowrap()
            .text_size(px(13.))
            .line_height(px(20.))
            .text_color(palette.text_primary)
            .cursor_text()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    this.input_context_menu(target, event, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    if matches!(target, FocusedTarget::SendFrom | FocusedTarget::SendTo) {
                        this.close_directory_picker();
                    }
                    if this.show_new_profile_modal && target != FocusedTarget::HostPickerSearch {
                        this.show_input_menu(target, window, cx);
                    }
                    this.focused_target = target;
                    this.sync_text_editor();
                    this.text_editor.selecting = true;
                    let offset = this.text_editor.index_at(event.position);
                    if event.click_count >= 2 {
                        this.text_editor.select_all();
                    } else {
                        this.text_editor.move_to(offset, event.modifiers.shift);
                    }
                    window.focus(&this.focus_handle, cx);
                    window.request_virtual_keyboard();
                    window.notify_text_selection_changed(&this.focus_handle);
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, window, cx| {
                    if this.focused_target == target && this.text_editor.selecting {
                        let offset = this.text_editor.index_at(event.position);
                        this.text_editor.move_to(offset, true);
                        window.notify_text_selection_changed(&this.focus_handle);
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.text_editor.selecting = false;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.text_editor.selecting = false;
                }),
            )
            .child(if target.key_area() {
                self.key_input_area(target, value, placeholder, palette, cx)
            } else {
                InputText::new(cx.entity(), target, value, placeholder, palette).into_any_element()
            });
        let input = if let Some(kind) = self.input_picker(target) {
            self.picker_input(input, kind, id, palette, cx)
        } else {
            input.into_any_element()
        };
        if let Some(label) = label {
            let wrapper = div().flex().flex_col().gap(px(4.0));
            let wrapper = if in_row {
                wrapper.flex_1().min_w(px(80.0))
            } else {
                wrapper.w_full().flex_shrink_0()
            };
            wrapper
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_secondary)
                        .child(label),
                )
                .child(input)
                .into_any_element()
        } else {
            input.into_any_element()
        }
    }

    fn render_terminal_tab(
        &self,
        tab: &WorkspaceTab,
        width: f32,
        palette: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let TabKind::LocalTerminal { session, .. } = &tab.kind else {
            return div().into_any_element();
        };
        let snapshot = std::rc::Rc::new(session.snapshot());
        let active = self.active_tab().is_some_and(|t| t.id == tab.id);
        let state = self.view_for_terminal(tab.id);
        let tracking = snapshot.mouse_tracking && snapshot.scrollback_offset == 0 && snapshot.alive;
        let focused = active
            && self.focused_target == FocusedTarget::TerminalViewport
            && !self.show_new_profile_modal;
        let tab_id = tab.id;
        let entity = cx.entity().downgrade();
        let frame = state.borrow_mut().frame(
            tab_id,
            &snapshot,
            cx.background_executor().now(),
            self.settings.settings().terminal_animations
                && !cx.reduce_motion()
                && self.terminal_preedit().is_empty(),
            focused,
        );
        state.borrow_mut().update_snapshot(tab_id, snapshot.clone());
        let links = if active && !tracking {
            self.terminal_links(tab, &snapshot, frame.offset_rows, palette, cx)
        } else {
            Vec::new()
        };
        let footer =
            self.render_terminal_footer(tab, &snapshot, session.shell(), width, palette, cx);
        let surface = crate::terminal_view::Surface::new(
            &snapshot,
            palette,
            self.pane_tint(palette.bg_terminal),
        );
        let canvas = crate::terminal_view::terminal_canvas(
            snapshot,
            frame,
            self.resolved_terminal_font.clone(),
            self.settings.settings().embedded_font_size,
            self.settings.settings().terminal_cursor_style,
            focused,
            if focused {
                self.terminal_preedit().to_string()
            } else {
                String::new()
            },
            surface,
            state,
            move |size, cx| {
                let _ = entity.update(cx, |this, cx| {
                    if let Some(tab) = this.tabs.iter().find(|tab| tab.id == tab_id) {
                        tab.resize_terminal(size);
                        this.reanchor_terminal_selection(tab_id);
                        cx.notify();
                    }
                });
            },
        );
        let movement = self.ui.motion.frame;
        let viewport = div()
            .id(("terminal-viewport", tab_id))
            .debug_selector(move || {
                if active {
                    "terminal-viewport".to_string()
                } else {
                    format!("terminal-viewport-{tab_id}")
                }
            })
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .min_w(px(0.0))
            .overflow_hidden()
            .px(px(workspace::TERMINAL_PAD_X))
            .py(px(workspace::TERMINAL_PAD_Y))
            .bg(surface.background)
            .when(!tracking, |s| s.cursor_text())
            .when(active && tracking, |s| {
                s.on_mouse_move(cx.listener(move |app, e: &gpui::MouseMoveEvent, _, cx| {
                    app.terminal_motion(tab_id, e, cx)
                }))
            })
            .when(active, |s| s.child(self.terminal_selection_events(cx)))
            .on_scroll(cx.listener(move |app, event: &gpui::ScrollEvent, _, cx| {
                app.terminal_wheel(tab_id, event, cx)
            }));
        let mut viewport = viewport;
        for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
            viewport = viewport
                .on_mouse_down(
                    button,
                    cx.listener(move |app, e: &gpui::MouseDownEvent, window, cx| {
                        app.terminal_press(tab_id, e, window, cx)
                    }),
                )
                .on_mouse_up(
                    button,
                    cx.listener(move |app, e: &gpui::MouseUpEvent, _, cx| {
                        app.terminal_release(tab_id, e, true, cx)
                    }),
                )
                .on_mouse_up_out(
                    button,
                    cx.listener(move |app, e: &gpui::MouseUpEvent, _, cx| {
                        app.terminal_release(tab_id, e, false, cx)
                    }),
                );
        }
        let viewport = viewport
            .child(
                div()
                    .relative()
                    .size_full()
                    .overflow_hidden()
                    .left(px((movement.page * 6. + movement.sidebar * 14.).round()))
                    // Preserve ANSI true colours on every frame, including blank cells.
                    .child(canvas)
                    .children(links),
            )
            .when(active, |s| s.child(self.render_terminal_input_bridge(cx)));
        let area = div()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .relative()
            .child(viewport);
        area.child(footer)
            .when(active, |s| s.children(self.terminal_targets(palette, cx)))
            .into_any_element()
    }

    fn restart_active_terminal(&mut self, cx: &mut Context<Self>) {
        let wake = self.make_wake();
        if let Some(id) = self.active_tab().map(|tab| tab.id) {
            self.file_ui.forget(id);
        }
        if let Some(tab) = self.active_tab_mut() {
            self.status_message = match tab.restart_terminal(Some(wake)) {
                Ok(()) => "终端会话已重启".into(),
                Err(err) => format!("重启失败：{err}"),
            };
            self.focused_target = FocusedTarget::TerminalViewport;
            cx.notify();
        }
    }

    fn setting_choices<T: Copy + PartialEq + 'static>(
        &self,
        options: &[(&'static str, &'static str, T, Option<Icon>)],
        current: T,
        indicator: &workspace::motion::Indicator,
        apply: fn(&mut Self, T, &'static str, &mut Context<Self>),
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut choices = div()
            .flex()
            .flex_wrap()
            .gap(px(3.))
            .rounded(px(8.))
            .bg(p.bg_surface_alt)
            .p(px(3.))
            .relative()
            .child(indicator.underlay(p.accent_soft, 6., self.motion_enabled(cx)));
        for (index, &(id, label, value, icon)) in options.iter().enumerate() {
            let active = value == current;
            let color = if active { p.accent } else { p.text_secondary };
            choices = choices.child(
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .h(px(29.))
                    .px(px(11.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .button_motion()
                    .whitespace_nowrap()
                    .text_color(color)
                    .relative()
                    .when_some(icon, |s, glyph| s.gap(px(6.)).child(glyph.draw(15., color)))
                    .when(active, |s| s.child(indicator.marker(index as u64)))
                    .when(!active, |s| s.hover(move |h| h.bg(p.bg_elevated)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        apply(this, value, label, cx);
                        this.persist_settings();
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        choices
    }

    fn render_terminals_manager_tab(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        const CONTENT_WIDTH: f32 = 680.;
        let font_size = self.settings.settings().embedded_font_size;
        let session_navigation = self.setting_choices(
            &[
                ("navigation-top", "顶栏", true, Some(Icon::TopTabs)),
                ("navigation-side", "侧栏", false, Some(Icon::Sidebar)),
            ],
            self.sidebar_collapsed(),
            &self.ui.motion.session_navigation,
            |this, collapsed, label, _| {
                this.settings.settings_mut().sidebar_collapsed = collapsed;
                this.status_message = format!("会话导航已切换为{label}");
            },
            p,
            cx,
        );
        let cursor_style = self.settings.settings().terminal_cursor_style;
        let cursor_choices = self.setting_choices(
            &[
                ("cursor-block", "方块", TerminalCursorStyle::Block, None),
                ("cursor-bar", "竖线", TerminalCursorStyle::Bar, None),
            ],
            cursor_style,
            &self.ui.motion.cursor_style,
            |this, style, label, _| {
                this.settings.settings_mut().terminal_cursor_style = style;
                this.status_message = format!("终端光标已切换为{label}");
            },
            p,
            cx,
        );
        let size_buttons = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .rounded(px(7.))
                    .bg(p.bg_surface_alt)
                    .p(px(2.))
                    .child(icon_button(
                        "terminal-font-smaller",
                        Icon::Minus,
                        "减小字号",
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.adjust_terminal_font_size(-1.);
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .w(px(42.))
                            .text_center()
                            .child(format!("{font_size:.0}")),
                    )
                    .child(icon_button(
                        "terminal-font-larger",
                        Icon::Plus,
                        "增大字号",
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.adjust_terminal_font_size(1.);
                            cx.notify();
                        }),
                    )),
            )
            .child(action_button(
                "terminal-font-reset",
                "恢复默认",
                false,
                p,
                cx.listener(|this, _, _, cx| {
                    this.reset_terminal_font_size();
                    cx.notify();
                }),
            ));
        let preview = div()
            .id("font-preview")
            .debug_selector(|| "font-preview".into())
            .w_full()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .overflow_x_scroll()
            .p(px(20.))
            .rounded(px(9.))
            .bg(p.bg_terminal)
            .border_1()
            .border_color(p.border)
            .font_family(self.preview_family().to_owned())
            .text_size(px(font_size))
            .line_height(px((font_size * 1.4).ceil()))
            .text_color(p.text_terminal)
            .whitespace_nowrap()
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(div().text_color(p.success).child("Rift "))
                    .child(div().text_color(p.accent).child("~ $ "))
                    .child("echo '你好，世界'"),
            )
            .child("你好，世界")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().text_color(p.accent).child("$"))
                    .child(
                        div()
                            .w(px(crate::terminal_view::cursor_width(
                                cursor_style,
                                font_size * 0.6,
                            )))
                            .h(px(font_size * 1.1))
                            .bg(p.accent),
                    ),
            );
        let section = |name: &'static str| {
            div()
                .mt(px(10.))
                .mb(px(3.))
                .text_size(px(14.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(name)
        };
        let shortcuts_on = self.settings.settings().shortcuts_enabled;
        let shortcut_master = div()
            .id("shortcuts-toggle")
            .debug_selector(|| "shortcuts-toggle".into())
            .button_motion()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_color(p.text_secondary)
            .child("全部")
            .child(workspace::motion::switch(f32::from(shortcuts_on), p))
            .on_click(cx.listener(|app, _, _, cx| {
                app.shortcut_capture = None;
                let settings = app.settings.settings_mut();
                settings.shortcuts_enabled = !settings.shortcuts_enabled;
                app.status_message.clear();
                app.persist_settings();
                cx.notify();
            }));
        let mut shortcuts = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .when(!shortcuts_on, |s| s.opacity(0.5));
        for (action_id, action, key) in workspace::SHORTCUTS {
            let id = format!("shortcut-{action_id}");
            let enabled = self.shortcut_enabled(action_id);
            let label = self.shortcut_label(action_id, key);
            let capturing = self.shortcut_capture.as_deref() == Some(action_id);
            let toggle_id = SharedString::from(format!("{id}-toggle"));
            let key_id = SharedString::from(format!("{id}-key"));
            let action_name = action_id.to_owned();
            let toggle_action = action_name.clone();
            let capture_action = action_name.clone();
            let display: SharedString = if capturing {
                "按下组合键…".into()
            } else {
                label.into()
            };
            let toggle = div()
                .id(toggle_id)
                .debug_selector(move || format!("shortcut-{action_id}-toggle"))
                .button_motion()
                .child(workspace::motion::switch(f32::from(enabled), p))
                .on_click(cx.listener(move |app, _, _, cx| {
                    if !app.settings.settings().shortcuts_enabled {
                        return;
                    }
                    app.shortcut_capture = None;
                    let entry = app
                        .settings
                        .settings_mut()
                        .shortcuts
                        .entry(toggle_action.clone())
                        .or_insert_with(|| rift_core::ShortcutBinding {
                            enabled: true,
                            binding: String::new(),
                        });
                    entry.enabled = !entry.enabled;
                    app.persist_settings();
                    cx.notify();
                }));
            let key_button = div()
                .id(key_id)
                .debug_selector(move || format!("shortcut-{action_id}-key"))
                .button_motion()
                .min_w(px(56.))
                .h(px(24.))
                .px(px(7.))
                .rounded(px(5.))
                .border_1()
                .border_color(if capturing { p.border_focus } else { p.border })
                .text_size(px(11.))
                .text_color(if capturing { p.accent } else { p.text_muted })
                .flex()
                .items_center()
                .justify_center()
                .child(display)
                .on_click(cx.listener(move |app, _, window, cx| {
                    window.focus(&app.focus_handle, cx);
                    if !app.settings.settings().shortcuts_enabled {
                        return;
                    }
                    app.shortcut_capture = Some(capture_action.clone());
                    app.status_message = format!("正在设置「{action}」，按下新的组合键，Esc 取消");
                    cx.notify();
                }));
            shortcuts = shortcuts.child(
                div()
                    .h(px(34.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_color(p.text_secondary)
                    .child(action)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(key_button)
                            .child(toggle),
                    ),
            );
        }
        let setting = |label: &'static str| {
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .justify_between()
                .flex_wrap()
                .gap(px(12.))
                .py(px(3.))
                .child(div().text_color(p.text_secondary).child(label))
        };
        let content = div()
            .w_full()
            .max_w(px(CONTENT_WIDTH))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(self.settings_header(p, cx))
            .child(setting("会话导航").child(session_navigation))
            .child(self.render_font_picker(preview, p, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(14.))
                    .child(setting("字号").child(size_buttons))
                    .child(setting("终端光标").child(cursor_choices)),
            )
            .child(div().mt(px(8.)).h(px(1.)).bg(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(section("快捷键"))
                    .child(shortcut_master),
            )
            .child(shortcuts);
        div()
            .id("terminals-manager-scroll")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .p(px(28.))
            .when(
                width < CONTENT_WIDTH + 2. * workspace::glass::TOOL_CLEARANCE,
                |s| s.pr(px(workspace::glass::TOOL_CLEARANCE)),
            )
            .child(content)
            .into_any_element()
    }

    fn reset_terminal_font_size(&mut self) {
        self.settings.settings_mut().embedded_font_size =
            rift_core::AppSettings::default().embedded_font_size;
        self.status_message = "已恢复默认字号".into();
        self.persist_settings();
    }

    fn adjust_terminal_font_size(&mut self, delta: f32) {
        let settings = self.settings.settings_mut();
        let next = (settings.embedded_font_size + delta).clamp(8.0, 36.0);
        if settings.embedded_font_size == next {
            return;
        }
        settings.embedded_font_size = next;
        self.status_message = format!("终端字号已设为 {:.0}", settings.embedded_font_size);
        self.persist_settings();
    }

    fn render_new_profile_modal(
        &self,
        palette: ThemePalette,
        viewport: gpui::Size<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let compact = viewport.height < px(520.);
        let identity = self.host_form.identity.is_some();
        let creating_key = self.host_form.creating_key;
        let gateway = self.host_form.nested() && !identity && !creating_key;
        let mut proto_row = div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .p(px(3.))
            .debug_selector(|| "profile-protocols".into())
            .my(px(if compact { 8. } else { 14. }))
            .gap(px(3.))
            .bg(palette.bg_window)
            .rounded(px(8.))
            .relative()
            .child(self.ui.motion.protocol.underlay(
                palette.accent_soft,
                6.,
                self.motion_enabled(cx),
            ));
        let new_identity = self
            .host_form
            .identity
            .as_ref()
            .is_some_and(|i| i.name.is_empty())
            && !self.host_form.nested();
        for &kind in ProtocolKind::ALL {
            if identity && matches!(kind, ProtocolKind::LocalTerminal | ProtocolKind::Sftp) {
                continue;
            }
            if kind == ProtocolKind::Sftp
                && !self
                    .editing_profile_id
                    .as_ref()
                    .or(self.host_form.copy_of.as_ref())
                    .and_then(|id| self.store.get(id))
                    .is_some_and(|p| p.kind() == ProtocolKind::Sftp)
            {
                continue;
            }
            let active = self.draft.protocol == kind;
            proto_row = proto_row.child(
                div()
                    .id(SharedString::from(format!("modal-proto-{}", kind.scheme())))
                    .debug_selector(move || format!("modal-proto-{}", kind.scheme()))
                    .flex_1()
                    .min_w(px(0.))
                    .h(px(32.))
                    .rounded(px(6.))
                    .flex()
                    .justify_center()
                    .items_center()
                    .text_size(px(13.))
                    .button_motion()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(if active {
                        palette.accent
                    } else {
                        palette.text_secondary
                    })
                    .relative()
                    .when(active, |s| {
                        s.child(self.ui.motion.protocol.marker(kind as u64))
                    })
                    .when(!active, |s| s.hover(move |s| s.bg(palette.bg_surface_alt)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_host_protocol(kind);
                        cx.notify();
                    }))
                    .child(kind.short_label()),
            );
        }

        // Metadata belongs to the connection and stays put when the protocol changes.
        let common = if !identity && !creating_key {
            let row = || {
                div()
                    .flex()
                    .items_end()
                    .gap(px(if compact { 8. } else { 10. }))
                    .flex_shrink_0()
            };
            let name_hint = self.draft.ssh_name_hint();
            let name = self.render_row_input_box(
                "modal-profile-name",
                FocusedTarget::ProfileName,
                &self.draft.name,
                if self.draft.protocol == ProtocolKind::Ssh {
                    name_hint.as_deref().unwrap_or("可选，支持 user@host:端口")
                } else {
                    "可选，自动命名"
                },
                palette,
                cx,
            );
            let group = self.render_row_input_box(
                "modal-profile-group",
                FocusedTarget::ProfileGroup,
                &self.draft.group,
                "未分组",
                palette,
                cx,
            );
            let tags = self.render_row_input_box(
                "modal-profile-tags",
                FocusedTarget::ProfileTags,
                &self.draft.tags,
                "选择或输入标签",
                palette,
                cx,
            );
            let metadata = div()
                .id("profile-metadata")
                .debug_selector(|| "profile-metadata".into())
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(10.))
                .mt(px(if compact { 6. } else { 13. }));
            Some(if compact {
                metadata.child(row().child(name).child(group).child(tags))
            } else {
                metadata
                    .child(row().child(name))
                    .child(row().child(group).child(tags))
            })
        } else {
            None
        };

        let mut fields =
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(if compact { 6. } else { 12. }));
        match self.draft.protocol {
            ProtocolKind::S3 | ProtocolKind::Smb if identity => {}
            ProtocolKind::LocalTerminal => {
                fields = fields
                    .child(self.render_col_input_box(
                        "modal-local-shell",
                        FocusedTarget::ProfileLocalShell,
                        &self.draft.local_shell,
                        "留空使用系统默认程序",
                        palette,
                        cx,
                    ))
                    .child(self.render_col_input_box(
                        "modal-local-cwd",
                        FocusedTarget::ProfileLocalCwd,
                        &self.draft.local_working_dir,
                        "留空使用默认目录",
                        palette,
                        cx,
                    ));
            }
            ProtocolKind::Ssh => {
                fields = self.ssh_fields(palette, compact, cx);
            }
            ProtocolKind::Sftp => {
                fields = fields.child(self.render_host_port_user(palette, cx)).child(
                    div()
                        .flex()
                        .gap(px(12.))
                        .flex_row()
                        .child(self.render_row_input_box(
                            "modal-remote-path",
                            FocusedTarget::ProfileRemotePath,
                            &self.draft.remote_path,
                            "/",
                            palette,
                            cx,
                        ))
                        .child(self.render_row_input_box(
                            "modal-sftp-key",
                            FocusedTarget::ProfileKeyPath,
                            &self.draft.key_path,
                            "可选，使用 SSH 默认配置",
                            palette,
                            cx,
                        )),
                );
            }
            ProtocolKind::Smb => {
                fields = fields
                    .child(self.render_host_port_user(palette, cx))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(12.0))
                            .child(self.render_row_input_box(
                                "modal-smb-share",
                                FocusedTarget::ProfileSmbShare,
                                &self.draft.smb_share,
                                "如 shared",
                                palette,
                                cx,
                            ))
                            .child(self.render_row_input_box(
                                "modal-smb-domain",
                                FocusedTarget::ProfileSmbDomain,
                                &self.draft.smb_domain,
                                "可选",
                                palette,
                                cx,
                            )),
                    )
                    .child(self.render_col_input_box(
                        "modal-smb-path",
                        FocusedTarget::ProfileRemotePath,
                        &self.draft.remote_path,
                        "/",
                        palette,
                        cx,
                    ));
            }
            ProtocolKind::S3 => {
                fields = fields
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(12.0))
                            .child(self.render_row_input_box(
                                "modal-s3-bucket",
                                FocusedTarget::ProfileS3Bucket,
                                &self.draft.s3_bucket,
                                "存储桶",
                                palette,
                                cx,
                            ))
                            .child(self.render_row_input_box(
                                "modal-s3-region",
                                FocusedTarget::ProfileS3Region,
                                &self.draft.s3_region,
                                "如 us-east-1",
                                palette,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(12.))
                            .flex_row()
                            .child(self.render_row_input_box(
                                "modal-s3-endpoint",
                                FocusedTarget::ProfileS3Endpoint,
                                &self.draft.s3_endpoint,
                                "https://…",
                                palette,
                                cx,
                            ))
                            .child(self.render_row_input_box(
                                "modal-s3-prefix",
                                FocusedTarget::ProfileS3Prefix,
                                &self.draft.s3_prefix,
                                "可选",
                                palette,
                                cx,
                            )),
                    )
                    .child(
                        if rift_core::S3Config::endpoint_requires_path_style(
                            &self.draft.s3_endpoint,
                        ) {
                            div()
                                .id("modal-s3-auto-style")
                                .debug_selector(|| "modal-s3-auto-style".into())
                                .flex()
                                .items_center()
                                .gap(px(7.))
                                .h(px(33.))
                                .text_size(px(12.))
                                .text_color(palette.text_secondary)
                                .child(Icon::Check.draw(15., palette.success))
                                .child("IP 和本机地址自动使用路径样式访问")
                                .into_any_element()
                        } else {
                            action_button(
                                "modal-s3-path-style",
                                if self.draft.s3_path_style {
                                    "路径样式访问：开启 ✓"
                                } else {
                                    "路径样式访问：关闭"
                                },
                                self.draft.s3_path_style,
                                palette,
                                cx.listener(|this, _, _, cx| {
                                    this.draft.s3_path_style = !this.draft.s3_path_style;
                                    cx.notify();
                                }),
                            )
                        },
                    );
            }
        }

        if self.draft.protocol.supports_filesystem() {
            fields = fields.child(self.storage_login_fields(palette, compact, cx));
        }

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(17.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(if self.host_form.key_text.is_some() {
                        "导入 SSH 密钥"
                    } else if creating_key {
                        "新建 SSH 密钥"
                    } else if identity {
                        if self
                            .host_form
                            .identity
                            .as_ref()
                            .is_some_and(|s| !s.name.is_empty())
                        {
                            "编辑通用凭据"
                        } else {
                            "新建通用凭据"
                        }
                    } else if gateway {
                        "新建跳板机"
                    } else if self.is_editing_profile() {
                        "编辑连接"
                    } else if self.host_form.copy_of.is_some() {
                        "复制连接"
                    } else {
                        "新建连接"
                    }),
            )
            .child(icon_button(
                "modal-dismiss",
                Icon::Close,
                "关闭    Esc",
                palette,
                cx.listener(|this, _, _, cx| {
                    this.close_new_profile_modal();
                    cx.notify();
                }),
            ));
        let buttons = div()
            .flex()
            .flex_shrink_0()
            .justify_end()
            .gap(px(8.))
            .pt(px(if compact { 12. } else { 18. }))
            .when(
                self.host_form.copy_of.is_some()
                    && self.draft.protocol != ProtocolKind::LocalTerminal
                    && self.host_form.selected.is_none(),
                |row| {
                    row.child(
                        div()
                            .id("copy-credentials")
                            .debug_selector(|| "copy-credentials".into())
                            .button_motion()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .text_size(px(12.))
                            .text_color(palette.text_secondary)
                            .child(workspace::motion::switch(
                                f32::from(self.host_form.copy_credentials),
                                palette,
                            ))
                            .child("复制已存凭据")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.host_form.copy_credentials = !this.host_form.copy_credentials;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                },
            )
            .child(action_button(
                "modal-cancel",
                "取消",
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.close_new_profile_modal();
                    cx.notify();
                }),
            ))
            .child(action_button(
                "modal-save",
                if self.host_form.saving {
                    "正在保存…"
                } else if self.host_form.key_text.is_some() {
                    "导入密钥"
                } else if creating_key {
                    "生成密钥对"
                } else if identity {
                    "保存凭据"
                } else if gateway {
                    "保存并使用"
                } else if self.is_editing_profile() {
                    "保存修改"
                } else if self.host_form.copy_of.is_some() {
                    "保存副本"
                } else {
                    "保存连接"
                },
                true,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.submit_profile(cx);
                    cx.notify();
                }),
            ));
        let card = div()
            .id("new-profile-modal-card")
            .debug_selector(|| "new-profile-modal-card".into())
            .w(px(if compact { 506. } else { 462. }))
            .max_w(gpui::relative(0.94))
            .max_h(gpui::relative(if viewport.height >= px(700.) {
                0.97
            } else {
                0.94
            }))
            .flex()
            .flex_col()
            .p(px(if compact { 14. } else { 20. }))
            .rounded(px(14.))
            .shadow_lg()
            .bg(palette.bg_surface)
            .border_1()
            .border_color(palette.border)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(header)
            .children(common)
            .when(
                (!identity || new_identity) && !creating_key && !gateway,
                |s| s.child(proto_row),
            )
            .when(
                (identity && !new_identity) || creating_key || gateway,
                |s| s.child(div().h(px(15.)).flex_shrink_0()),
            )
            .child(
                div()
                    .id("profile-fields")
                    .debug_selector(|| "profile-fields".into())
                    .on_scroll(cx.listener(|app, _, _, cx| {
                        if app.host_form.picker.is_some() {
                            app.close_host_picker();
                            cx.notify();
                        }
                    }))
                    .track_scroll(&self.host_form.scroll)
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .child(
                        fields
                            .relative()
                            .top(px((self.ui.motion.frame.fields * 6.).round()))
                            .opacity(1. - self.ui.motion.frame.fields * 0.38),
                    ),
            )
            .children(self.draft.error.as_ref().map(|message| {
                div()
                    .pt(px(8.))
                    .text_size(px(12.))
                    .text_color(palette.danger)
                    .child(message.clone())
            }))
            .child(buttons);
        self.host_sheet(card, viewport, palette, cx)
    }

    fn render_host_port_user(&self, palette: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_row()
            .gap(px(12.))
            .child(self.render_row_input_box(
                "modal-host",
                FocusedTarget::ProfileHost,
                &self.draft.host,
                "IP 地址或域名",
                palette,
                cx,
            ))
            .child(
                div()
                    .w(px(82.))
                    .flex_shrink_0()
                    .flex()
                    .child(self.render_row_input_box(
                        "modal-port",
                        FocusedTarget::ProfilePort,
                        &self.draft.port,
                        "端口",
                        palette,
                        cx,
                    )),
            )
            .child(div().w(gpui::relative(0.30)).flex_shrink_0().flex().child(
                self.render_row_input_box(
                    "modal-username",
                    FocusedTarget::ProfileUsername,
                    &self.draft.username,
                    "用户名",
                    palette,
                    cx,
                ),
            ))
            .into_any_element()
    }
}

impl Focusable for RiftApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RiftApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(feature = "online")]
        if !self.showing_reign() {
            self.reign.leave_page();
        }
        self.render_workspace(window, cx)
    }
}

const PREFERRED_MONOSPACE_FAMILIES: &[&str] = &[
    "Menlo",
    "SF Mono",
    "JetBrains Mono",
    "Fira Code",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Ubuntu Mono",
    "Noto Sans Mono",
    "Noto Mono",
    "Consolas",
    "Cascadia Mono",
    "Cascadia Code",
    "Courier New",
    "Courier",
    "FreeMono",
    "Cousine",
    "Hack",
    "Inconsolata",
    "Source Code Pro",
    "IBM Plex Mono",
];

/// Resolves a configured embedded terminal font family against the fonts reported by the active
/// platform text system, falling back to an installed monospace family when a generic alias
/// (such as `"monospace"`) or unavailable font name is configured.
pub fn resolve_terminal_font_family(configured: &str, available_fonts: &[String]) -> String {
    let trimmed = configured.trim();
    if available_fonts.is_empty() {
        return trimmed.to_string();
    }

    let is_generic_alias = trimmed.eq_ignore_ascii_case("monospace")
        || trimmed.eq_ignore_ascii_case("sans-serif")
        || trimmed.eq_ignore_ascii_case("serif");

    if !is_generic_alias {
        if let Some(exact) = available_fonts.iter().find(|f| f.as_str() == trimmed) {
            return exact.clone();
        }
        if let Some(ci) = available_fonts
            .iter()
            .find(|f| f.eq_ignore_ascii_case(trimmed))
        {
            return ci.clone();
        }
    }

    for candidate in PREFERRED_MONOSPACE_FAMILIES {
        if let Some(found) = available_fonts
            .iter()
            .find(|f| f.eq_ignore_ascii_case(candidate))
        {
            return found.clone();
        }
    }

    if let Some(mono) = available_fonts.iter().find(|f| {
        let lower = f.to_ascii_lowercase();
        lower.contains("mono")
            || lower.contains("courier")
            || lower.contains("consolas")
            || lower.contains("menlo")
    }) {
        return mono.clone();
    }

    trimmed.to_string()
}

/// Splits a terminal screen row at a 0-based VT100 display column (`cursor_col`) into
/// `(before, cursor_cell, after)`, respecting Unicode character display widths (such as
/// 2-column CJK ideographs and 0-width combining marks) and padding with spaces when
/// `cursor_col` extends past the trimmed end of `line`.
pub fn split_line_at_display_col(line: &str, cursor_col: usize) -> (String, String, String) {
    let mut before = String::new();
    let mut cursor = String::new();
    let mut after = String::new();

    enum Phase {
        Before,
        InCursor,
        After,
    }

    let mut phase = Phase::Before;
    let mut col = 0usize;

    for ch in line.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        match phase {
            Phase::Before => {
                if w == 0 {
                    before.push(ch);
                } else if col + w <= cursor_col {
                    before.push(ch);
                    col += w;
                } else {
                    cursor.push(ch);
                    col += w;
                    phase = Phase::InCursor;
                }
            }
            Phase::InCursor => {
                if w == 0 {
                    cursor.push(ch);
                } else {
                    after.push(ch);
                    phase = Phase::After;
                }
            }
            Phase::After => {
                after.push(ch);
            }
        }
    }

    if cursor.is_empty() {
        if cursor_col > col {
            for _ in 0..(cursor_col - col) {
                before.push(' ');
            }
        }
        cursor.push(' ');
    }

    (before, cursor, after)
}

fn alert_box(message: impl Into<SharedString>, bg: gpui::Rgba, fg: gpui::Rgba) -> AnyElement {
    div()
        .p(px(10.0))
        .rounded(px(6.0))
        .bg(bg)
        .border_1()
        .border_color(fg)
        .text_xs()
        .text_color(fg)
        .child(message.into())
        .into_any_element()
}

fn action_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    primary: bool,
    palette: ThemePalette,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let id_str: SharedString = id.into();
    let selector = id_str.to_string();
    div()
        .id(id_str)
        .debug_selector(move || selector)
        .flex_shrink_0()
        .whitespace_nowrap()
        .h(px(33.))
        .flex()
        .items_center()
        .justify_center()
        .px(px(13.))
        .rounded(px(7.))
        .bg(if primary {
            palette.accent
        } else {
            palette.bg_surface_alt
        })
        .border_1()
        .border_color(if primary {
            palette.accent
        } else {
            palette.bg_surface_alt
        })
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(if primary {
            palette.text_on_accent
        } else {
            palette.text_primary
        })
        .button_motion()
        .hover(move |style| {
            style.bg(if primary {
                palette.border_focus
            } else {
                palette.bg_elevated
            })
        })
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

/// Translates GPUI [`KeyDownEvent`]s into VT100/ANSI PTY byte sequences for direct interactive
/// keyboard input in the embedded terminal viewport.
fn key_event_to_pty_bytes(event: &KeyDownEvent, application_cursor: bool) -> Option<Vec<u8>> {
    crate::terminal_view::key_bytes(event, application_cursor)
}

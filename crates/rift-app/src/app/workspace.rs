//! Session navigation lives in the sidebar or the compact title bar, never both. Menus live
//! outside scrolled content so neither a narrow window nor a long profile list clips them.
use super::*;
use gpui::{
    Anchor, ClickEvent, FontWeight, MouseDownEvent, Pixels, Point, ScrollHandle, anchored, point,
    prelude::FluentBuilder,
};
mod caption;
pub(super) mod glass;
mod groups;
mod hardware;
mod library;
pub(super) mod motion;
mod picker;
mod systems;
mod tabs;

const SIDEBAR: f32 = 212.;
const BAR: f32 = 46.;
const STATUS_HEIGHT: f32 = 28.;
const TERMINAL_FOOTER: f32 = 29.;
pub(super) const TERMINAL_PAD_X: f32 = 16.;
pub(super) const TERMINAL_PAD_Y: f32 = 12.;

#[derive(Default)]
pub(super) struct Workspace {
    pub(super) unified_titlebar: bool,
    pub(super) windows_caption: bool,
    viewport: Option<(gpui::Size<Pixels>, Arc<gpui::TextSystem>)>,
    pub(super) motion: motion::Motion,
    blurred: Option<bool>,
    activation: Option<gpui::Subscription>,
    library: library::Library,
    local_hardware: Option<rift_core::HostHardware>,
    last_identification: std::collections::HashMap<String, std::time::Instant>,
    pub(super) groups: groups::Groups,
    picker: picker::Picker,
    systems: std::collections::HashMap<u64, systems::Observation>,
    rename_input: String,
    highlights: [glass::Highlight; 4],
    tool_peek: Option<gpui::Bounds<Pixels>>,
    menu: Option<(Menu, Point<Pixels>)>,
    previous_focus: Option<FocusedTarget>,
    pub(super) resume_command: Option<u64>,
    /// Origin by stable session id, independent of the position of pinned panes.
    pub(super) return_tabs: std::collections::BTreeMap<u64, u64>,
    last_session: Option<u64>,
    session_scroll: ScrollHandle,
    tab_scroll: ScrollHandle,
    tab_tail: ScrollHandle,
    revealed_tab: Option<(u64, Pixels, Pixels, bool, Option<usize>)>,
    dragged_tab: Option<u64>,
    insertion: Option<tabs::Insertion>,
}

impl Workspace {
    pub(super) fn menu_open(&self) -> bool {
        self.menu.is_some()
    }
}

fn sidebar_size(width: f32, collapsed: bool) -> f32 {
    if collapsed {
        0.
    } else {
        (width * 0.30).clamp(196., SIDEBAR)
    }
}

fn drag_titlebar(event: &MouseDownEvent, window: &mut Window, _: &mut App) {
    if event.click_count == 2 {
        window.titlebar_double_click();
    } else {
        window.start_window_move();
    }
}

#[derive(Clone)]
pub(super) enum Menu {
    Groups,
    Protocol {
        include_groups: bool,
        include_layout: bool,
    },
    Profile(String),
    Details(String),
    Session(u64),
    Delete(String),
    Input,
    Terminal,
    Edits,
    Transfers,
}

pub(super) const SHORTCUTS: [(&str, &str, &str); 13] = [
    ("library", "连接中心", "p"),
    ("search", "搜索连接或会话", "k"),
    ("new-session", "新建会话", "t"),
    ("new-connection", "新建连接", "n"),
    ("transfers", "文件传输", "o"),
    ("command", "切换命令栏", "l"),
    ("sidebar", "切换侧栏与顶栏", "b"),
    ("tabs", "切换标签", "1"),
    ("close", "关闭当前标签", "w"),
    ("settings", "终端设置", "comma"),
    ("zoom-in", "放大终端", "plus"),
    ("zoom-out", "缩小终端", "minus"),
    ("zoom-reset", "恢复默认字号", "0"),
];

fn normalized_key(key: &str) -> &str {
    match key {
        "," => "comma",
        "+" | "add" | "numpadadd" => "plus",
        "-" | "subtract" | "numpadsubtract" => "minus",
        _ => key,
    }
}

pub(super) fn binding_from_event(event: &KeyDownEvent) -> String {
    let mods = event.keystroke.modifiers;
    let mut parts: Vec<String> = Vec::new();
    if mods.platform {
        parts.push("cmd".into());
    }
    if mods.control {
        parts.push("ctrl".into());
    }
    if mods.shift {
        parts.push("shift".into());
    }
    if mods.alt {
        parts.push("alt".into());
    }
    parts.push(normalized_key(&event.keystroke.key).to_ascii_lowercase());
    parts.join("+")
}

fn default_binding(key: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("cmd+{}", key.to_ascii_lowercase())
    } else if matches!(key, "plus" | "minus" | "0") {
        format!("ctrl+{key}")
    } else {
        format!("ctrl+shift+{}", key.to_ascii_lowercase())
    }
}

pub(super) fn zoom_modifier(mods: gpui::Modifiers) -> bool {
    let primary = if cfg!(target_os = "macos") {
        mods.platform && !mods.control
    } else {
        mods.control && !mods.platform
    };
    primary && !mods.alt
}

fn binding_parts(binding: &str) -> (bool, bool, bool, bool, &str) {
    let mut platform = false;
    let mut control = false;
    let mut shift = false;
    let mut alt = false;
    let mut key = "";
    for part in binding.split('+') {
        match part {
            "cmd" => platform = true,
            "ctrl" => control = true,
            "shift" => shift = true,
            "alt" | "option" => alt = true,
            value if !value.is_empty() => key = value,
            _ => {}
        }
    }
    (platform, control, shift, alt, key)
}

impl RiftApp {
    pub(super) fn shortcut_enabled(&self, action: &str) -> bool {
        self.settings.settings().shortcuts_enabled
            && self
                .settings
                .settings()
                .shortcuts
                .get(action)
                .is_none_or(|shortcut| shortcut.enabled)
    }

    pub(super) fn shortcut_binding(&self, action: &str, key: &str) -> String {
        self.settings
            .settings()
            .shortcuts
            .get(action)
            .map(|shortcut| shortcut.binding.clone())
            .filter(|binding| !binding.is_empty())
            .unwrap_or_else(|| default_binding(key))
    }

    pub(super) fn shortcut_label(&self, action: &str, key: &str) -> String {
        let binding = self.shortcut_binding(action, key);
        let (platform, control, shift, alt, key) = binding_parts(&binding);
        let mut label = String::new();
        if platform {
            label.push('⌘');
        }
        if control {
            label.push_str(if cfg!(target_os = "macos") {
                "⌃"
            } else {
                "Ctrl+"
            });
        }
        if shift {
            label.push_str(if cfg!(target_os = "macos") {
                "⇧"
            } else {
                "Shift+"
            });
        }
        if alt {
            label.push_str(if cfg!(target_os = "macos") {
                "⌥"
            } else {
                "Alt+"
            });
        }
        let key = match (action, key) {
            ("tabs", _) => "1–9",
            (_, "comma") => ",",
            (_, "plus") => "+",
            (_, "minus") => "−",
            _ => key,
        };
        label.push_str(&key.to_ascii_uppercase());
        label
    }

    pub(super) fn shortcut_hint(&self, action: &str, title: &str) -> String {
        if self.shortcut_enabled(action)
            && let Some((_, _, key)) = SHORTCUTS.iter().find(|(id, _, _)| *id == action)
        {
            format!("{title}    {}", self.shortcut_label(action, key))
        } else {
            title.to_owned()
        }
    }

    fn configured_action(&self, event: &KeyDownEvent) -> Option<&'static str> {
        if !self.settings.settings().shortcuts_enabled {
            return None;
        }
        let mods = event.keystroke.modifiers;
        let actual_key = normalized_key(&event.keystroke.key);
        let default_mods = if cfg!(target_os = "macos") {
            mods.platform && !mods.control && !mods.shift && !mods.alt
        } else {
            mods.control && mods.shift && !mods.platform && !mods.alt
        };
        SHORTCUTS.into_iter().find_map(|(id, _, default_key)| {
            let saved = self.settings.settings().shortcuts.get(id);
            if saved.is_some_and(|s| !s.enabled) {
                return None;
            }
            let (modifiers_match, key) = if let Some(saved) =
                saved.filter(|s| !s.binding.is_empty())
            {
                let (cmd, ctrl, shift, alt, key) = binding_parts(&saved.binding);
                (
                    (mods.platform, mods.control, mods.shift, mods.alt) == (cmd, ctrl, shift, alt),
                    normalized_key(key),
                )
            } else if id.starts_with("zoom-") {
                // The main '+' key can be reported as '=', Shift+= or '+'.
                let key = if id == "zoom-in" && matches!(actual_key, "=" | "equal") {
                    actual_key
                } else {
                    default_key
                };
                (zoom_modifier(mods) && (!mods.shift || id == "zoom-in"), key)
            } else {
                (default_mods, default_key)
            };
            let matches = if id == "tabs" {
                matches!(actual_key.as_bytes(), [b'1'..=b'9'])
            } else {
                actual_key.eq_ignore_ascii_case(key)
            };
            (modifiers_match && matches).then_some(id)
        })
    }

    pub(super) fn capture_shortcut(&mut self, action: String, event: &KeyDownEvent) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            self.status_message = "已取消快捷键设置".into();
            return;
        }
        let mods = event.keystroke.modifiers;
        let function_key = key
            .strip_prefix('f')
            .and_then(|f| f.parse::<u8>().ok())
            .is_some_and(|n| (1..=24).contains(&n));
        let conflict = self.configured_action(event).filter(|id| *id != action);
        if !mods.platform && !mods.control && !mods.alt && !function_key {
            self.status_message = "请使用带修饰键的组合键或功能键".into();
        } else if action == "tabs" && !matches!(key.as_bytes(), [b'1'..=b'9']) {
            self.status_message = "切换标签请按组合键和数字 1 到 9".into();
        } else if let Some((_, name, _)) = SHORTCUTS.iter().find(|(id, _, _)| Some(*id) == conflict)
        {
            self.status_message = format!("快捷键已用于「{name}」，请换一个组合键");
        } else {
            let mut binding = binding_from_event(event);
            if action == "tabs" {
                binding.pop();
                binding.push('1');
            }
            self.settings.settings_mut().shortcuts.insert(
                action,
                rift_core::ShortcutBinding {
                    enabled: true,
                    binding,
                },
            );
            self.status_message = "快捷键已更新".into();
            self.persist_settings();
            return;
        }
        self.shortcut_capture = Some(action);
    }
}

pub(super) fn keycap(text: impl Into<SharedString>, p: ThemePalette) -> gpui::Div {
    div()
        .flex_shrink_0()
        .text_size(px(11.))
        .line_height(px(18.))
        .text_color(p.text_muted)
        .px(px(5.))
        .rounded(px(4.))
        .border_1()
        .border_color(p.border)
        .child(text.into())
}

fn is_utility(tab: &WorkspaceTab) -> bool {
    matches!(tab.kind, TabKind::TerminalsManager | TabKind::PortForwards)
}

fn shell_name(config: &LocalTerminalConfig) -> String {
    let program = rift_core::resolve_default_shell(config);
    std::path::Path::new(&program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&program)
        .to_owned()
}

fn profile_subtitle(profile: &ConnectionProfile) -> Option<String> {
    match &profile.config {
        ConnectionConfig::LocalTerminal(config) => {
            let shell = shell_name(config);
            Some(if let Some(path) = &config.working_dir {
                let folder = path
                    .file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy();
                format!("{shell}  ·  {folder}")
            } else {
                shell
            })
        }
        ConnectionConfig::Ssh(config) => Some(config.display_address()),
        _ => Some(profile.endpoint_summary()),
    }
}

impl RiftApp {
    // A bright window behind dark glass (or the inverse) can wash out small labels.
    fn chrome_palette(&self, mut p: ThemePalette) -> ThemePalette {
        if self.settings.settings().window_material != WindowMaterial::Solid
            && self.ui.motion.theme_settled()
        {
            if self.is_dark_mode() {
                p.text_muted = gpui::rgb(0xb8bccb);
                p.text_secondary = gpui::rgb(0xd2d5e1);
            } else {
                p.text_muted = gpui::rgb(0x4b5061);
                p.text_secondary = gpui::rgb(0x373b4b);
            }
        }
        p
    }

    // Paint only one layer over the native backdrop. A full-size opaque root, or a second
    // fill under the terminal grid, would hide the material even with OS blur enabled.
    fn chrome_tint(&self, p: ThemePalette) -> gpui::Rgba {
        let mut color = p.bg_surface;
        if self.settings.settings().window_material != WindowMaterial::Solid {
            color.a = if self.is_dark_mode() { 0.74 } else { 0.80 };
        }
        color
    }

    pub(super) fn pane_tint(&self, mut color: gpui::Rgba) -> gpui::Rgba {
        if self.settings.settings().window_material == WindowMaterial::FrostedWindow {
            color.a = if self.is_dark_mode() { 0.86 } else { 0.89 };
        }
        color
    }

    pub fn sidebar_collapsed(&self) -> bool {
        self.settings.settings().sidebar_collapsed
    }

    pub(super) fn toggle_sidebar(&mut self) {
        let collapsed = !self.sidebar_collapsed();
        self.settings.settings_mut().sidebar_collapsed = collapsed;
        self.persist_settings();
    }

    fn open_menu(&mut self, menu: Menu, position: Point<Pixels>) {
        self.ui.previous_focus = Some(self.focused_target);
        self.ui.menu = Some((menu, position));
        self.focused_target = FocusedTarget::None;
    }

    pub(super) fn terminal_right_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if cx.has_active_drag() || self.show_new_profile_modal || self.ui.menu.is_some() {
            return;
        }
        window.focus(&self.focus_handle, cx);
        cx.stop_propagation();
        if event.modifiers.shift
            || self.file_ui.control_down
            || self
                .active_tab()
                .is_some_and(|t| t.remote().is_some_and(|s| !s.status().writable))
            || matches!(self.active_tab().map(|t| &t.kind), Some(TabKind::LocalTerminal { session, .. }) if !session.is_alive())
        {
            self.open_menu(Menu::Terminal, event.position);
        } else if !event.first_mouse && !self.composing_text() {
            self.focused_target = FocusedTarget::TerminalViewport;
            self.paste_terminal(cx);
        }
        cx.notify();
    }

    pub(super) fn begin_profile_form(&mut self) {
        self.hide_credential();
        self.ui.menu = None;
        self.ui.previous_focus.get_or_insert(self.focused_target);
        self.show_new_profile_modal = true;
        self.host_form = Default::default();
        self.text_editor.clear_secret();
        self.focused_target = if self.draft.protocol == ProtocolKind::Ssh {
            FocusedTarget::ProfileHost
        } else {
            FocusedTarget::ProfileName
        };
    }

    pub(super) fn restore_workspace_focus(&mut self) {
        self.clear_edit_confirm();
        self.ui.menu = None;
        let previous = self.ui.previous_focus.take();
        self.focused_target = match (previous, self.active_tab().map(|t| &t.kind)) {
            (Some(FocusedTarget::TerminalCommand), Some(TabKind::LocalTerminal { .. })) => {
                FocusedTarget::TerminalCommand
            }
            (_, Some(TabKind::LocalTerminal { .. })) => FocusedTarget::TerminalViewport,
            (_, Some(TabKind::NewSession { .. })) => FocusedTarget::SessionSearch,
            (_, None) if self.showing_devices() || self.showing_reign() => FocusedTarget::None,
            (_, None) => FocusedTarget::ConnectionSearch,
            _ => FocusedTarget::None,
        };
    }

    pub fn open_quick_uri_async(&mut self, cx: &mut Context<Self>) {
        let raw = self.quick_uri.trim();
        if raw.is_empty() {
            cx.notify();
            return;
        }
        let address = if !raw.contains("://") && raw.contains('@') {
            format!("ssh://{raw}")
        } else {
            raw.to_owned()
        };
        match parse_quick_uri(&address) {
            Ok(profile) => {
                self.restore_workspace_focus();
                self.quick_uri.clear();
                self.open_profile_async(profile, cx);
            }
            Err(error) => {
                self.status_message = error.to_string();
            }
        }
        cx.notify();
    }

    pub(super) fn toggle_command_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focused_target = if self.focused_target == FocusedTarget::TerminalCommand {
            FocusedTarget::TerminalViewport
        } else {
            FocusedTarget::TerminalCommand
        };
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn handle_workspace_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        if self.show_new_profile_modal {
            return false;
        }
        if let Some((Menu::Groups, _)) = &self.ui.menu {
            return self.groups_key(key);
        }
        if self.ui.menu.is_some() {
            if key == "escape" {
                self.restore_workspace_focus();
                return true;
            }
            // Menus must never send ordinary text or shortcuts to the PTY underneath.
            return true;
        }
        if self.font_key(event, window, cx) || self.handle_session_key(event, window, cx) {
            return true;
        }
        if self.active_tab.is_none() && self.handle_library_key(event, window, cx) {
            return true;
        }
        if key == "escape" && self.focused_target == FocusedTarget::TerminalCommand {
            self.restore_workspace_focus();
            return true;
        }
        match self.configured_action(event) {
            Some("library") => self.show_library(window, cx),
            Some("new-session" | "search") => self.new_session(window, cx),
            Some("new-connection") => self.open_new_profile_modal(None),
            Some("sidebar") => self.toggle_sidebar(),
            Some("settings") => self.open_terminals_manager_tab(),
            Some("transfers") => self.show_transfers(window, cx),
            Some("close") if self.active_tab.is_some() => {
                self.close_tab_async(self.active_tab.unwrap(), cx)
            }
            Some("command")
                if matches!(
                    self.active_tab().map(|t| &t.kind),
                    Some(TabKind::LocalTerminal { .. })
                ) =>
            {
                self.toggle_command_input(window, cx);
            }
            Some(action @ ("zoom-in" | "zoom-out" | "zoom-reset"))
                if matches!(
                    self.focused_target,
                    FocusedTarget::TerminalViewport | FocusedTarget::TerminalCommand
                ) && matches!(
                    self.active_tab().map(|t| &t.kind),
                    Some(TabKind::LocalTerminal { .. })
                ) =>
            {
                match action {
                    "zoom-in" => self.adjust_terminal_font_size(1.),
                    "zoom-out" => self.adjust_terminal_font_size(-1.),
                    _ => self.reset_terminal_font_size(),
                }
            }
            Some("tabs") => {
                let n = usize::from(key.as_bytes()[0] - b'1');
                if let Some(&idx) = self.navigation_indices(false).get(n) {
                    self.select_tab(idx);
                }
            }
            _ => return false,
        }
        true
    }

    // A shell can read TIOCGWINSZ and draw a prompt before the first canvas
    // is painted. Give it the new tab's grid, independent of the previous
    // tab's file panel, and let the canvas handle subsequent resizes.
    pub(super) fn initial_terminal_size(&self) -> rift_core::TerminalSize {
        let Some((viewport, system)) = &self.ui.viewport else {
            return rift_core::TerminalSize::DEFAULT;
        };
        let width = f32::from(viewport.width);
        let (cell_width, line_height) = crate::terminal_view::cell_metrics(
            system,
            &gpui::font(self.resolved_terminal_font.clone()),
            px(self.settings.settings().embedded_font_size.clamp(8., 36.)),
        );
        crate::terminal_view::grid_size(
            (width - sidebar_size(width, self.sidebar_collapsed()) - 2. * TERMINAL_PAD_X).round(),
            f32::from(viewport.height) - BAR - TERMINAL_FOOTER - 2. * TERMINAL_PAD_Y,
            cell_width,
            line_height,
        )
    }

    pub(super) fn render_workspace(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        self.ui.viewport = Some((window.viewport_size(), cx.text_system().clone()));
        let blurred = self.settings.settings().window_material != WindowMaterial::Solid;
        if self.ui.blurred.replace(blurred) != Some(blurred) {
            window.set_background_appearance(if blurred {
                gpui::WindowBackgroundAppearance::Blurred
            } else {
                gpui::WindowBackgroundAppearance::Opaque
            });
        }
        if !self
            .active_tab()
            .is_some_and(|tab| matches!(tab.kind, TabKind::TerminalsManager))
        {
            self.shortcut_capture = None;
        }
        self.prepare_panes(cx);
        self.process_ssh_events(cx);
        self.observe_terminal_systems(cx);
        self.ensure_local_hardware(cx);
        self.sync_terminal_send(cx);
        self.sync_management(cx);
        let mods = window.modifiers();
        self.ui.activation.get_or_insert_with(|| {
            cx.observe_window_activation(window, |app, window, cx| {
                // Key-up may have been delivered to a different application.
                app.file_ui.control_down = cfg!(target_os = "macos")
                    && window.is_window_active()
                    && window.modifiers().control;
                #[cfg(target_os = "macos")]
                if app.ui.unified_titlebar && window.is_window_active() {
                    app.sync_motion_preference(cx);
                }
                if !window.is_window_active() {
                    app.text_editor.menu = None;
                    app.pointer = Default::default();
                    app.hide_credential();
                    if app.terminal_view_state.borrow().is_selecting() {
                        app.cancel_terminal_gesture();
                    }
                    app.ui.tool_peek = None;
                    app.cancel_file_resize();
                    app.cancel_marquee(false);
                    app.terminal_view_state.borrow_mut().reset_motion();
                }
                cx.notify();
            })
        });
        self.file_ui.intent =
            if self.focused_target == FocusedTarget::TerminalViewport && !cx.has_active_drag() {
                files::TerminalIntent::for_modifiers(mods, cx)
            } else {
                files::TerminalIntent::Copy
            };
        let compact = self.sidebar_collapsed();
        let traffic_lights = self.ui.unified_titlebar && !window.is_fullscreen();
        let active_id = self.active_tab().map(|tab| tab.id);
        if self.active_tab().is_some_and(|t| !is_utility(t)) {
            self.ui.last_session = active_id;
        }
        if self.ui.revealed_tab.map(|r| r.0) != active_id
            && !self
                .ui
                .revealed_tab
                .zip(active_id)
                .is_some_and(|(r, new)| self.panes.together(r.0, new))
        {
            self.pointer = Default::default();
            self.cancel_terminal_gesture();
            self.terminal_view_state.borrow_mut().reset_motion();
        }
        let visible = self.active_tab.and_then(|index| {
            self.navigation_indices(compact)
                .iter()
                .position(|&i| i == index)
        });
        let reveal = active_id.map(|id| {
            (
                id,
                window.viewport_size().width,
                window.viewport_size().height,
                compact,
                visible,
            )
        });
        if self.ui.revealed_tab != reveal {
            self.ui.tool_peek = None;
            self.cancel_file_resize();
            self.cancel_marquee(false);
            self.ui.revealed_tab = reveal;
            if let Some(visible) = visible {
                self.navigation_scroll().scroll_to_item(visible);
            }
        }
        self.update_tab_drag(window, cx);
        self.ensure_follow_task(cx);
        self.prepare_file_scrolls();
        let p = self.update_motion(window, cx);
        let chrome = self.chrome_palette(p);
        // Only the toggle changes navigation mode. A small window reduces
        // column widths, keeping the user's chosen sidebar visible.
        let window_width = f32::from(window.viewport_size().width);
        let sidebar_width = sidebar_size(window_width, compact);
        let available = (window_width - sidebar_width).max(1.);
        let content = match self.active_tab() {
            Some(tab) => match &tab.kind {
                TabKind::LocalTerminal { .. } => {
                    self.render_terminal_workspace(tab, available, p, cx)
                }
                TabKind::FileBrowser { .. } | TabKind::RemoteProfile { .. } => self.render_files(
                    tab.files().expect("file workspace"),
                    available,
                    (f32::from(window.viewport_size().height) - BAR).max(1.),
                    window,
                    p,
                    cx,
                ),
                TabKind::NewSession { .. } => self.render_session_picker(available, p, cx),
                TabKind::TerminalsManager => self.render_terminals_manager_tab(available, p, cx),
                TabKind::PortForwards => self.render_forwards(available, p, cx),
            },
            None => self.render_connection_center(available, p, cx),
        };
        let terminal = matches!(
            self.active_tab().map(|tab| &tab.kind),
            Some(TabKind::LocalTerminal { .. })
        );
        let file_workspace = matches!(
            self.active_tab().map(|t| &t.kind),
            Some(TabKind::FileBrowser { .. } | TabKind::RemoteProfile { .. })
        );
        let frame = self.ui.motion.frame;
        let mut main = div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .flex()
            .flex_col()
            .child(self.render_tab_strip(chrome, window, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .overflow_hidden()
                    .when(!terminal && !file_workspace, |s| {
                        s.bg(self.pane_tint(p.bg_window))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h(px(0.))
                            .min_w(px(0.))
                            .relative()
                            .when(!terminal && !file_workspace, |s| {
                                let (dx, dy) = if self.showing_picker() {
                                    (0., 12. * frame.page.abs())
                                } else {
                                    (12. * frame.page, 0.)
                                };
                                s.left(px((dx + 16. * frame.sidebar).round()))
                                    .top(px(dy.round()))
                                    .opacity(
                                        1. - 0.40 * frame.page.abs().max(0.5 * frame.sidebar.abs()),
                                    )
                            })
                            .child(content),
                    ),
            );
        if matches!(
            self.active_tab().map(|t| &t.kind),
            Some(TabKind::TerminalsManager)
        ) {
            main = main.child(self.render_status_bar(chrome));
        }
        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .flex_row()
            .overflow_hidden()
            .text_color(p.text_primary)
            .text_size(px(13.))
            .line_height(px(20.))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_modifiers_changed(cx.listener(
                move |app, event: &gpui::ModifiersChangedEvent, _, cx| {
                    app.file_ui.control_down = cfg!(target_os = "macos") && event.modifiers.control;
                    if terminal {
                        cx.notify();
                    }
                },
            ))
            .when(!compact, |root| {
                root.child(self.render_sidebar(sidebar_width, traffic_lights, chrome, cx))
            })
            .child(main);
        if cx.has_active_drag()
            || self.file_ui.sweeping()
            || (terminal
                && (self.file_ui.picked.is_some()
                    || self.terminal_view_state.borrow().dragging_selection()))
        {
            self.ui.highlights = Default::default();
            self.ui.tool_peek = None;
        } else {
            if let Some(zone) = self.ui.tool_peek {
                root =
                    root.on_mouse_move(cx.listener(move |app, e: &gpui::MouseMoveEvent, _, cx| {
                        if !zone.contains(&e.position) {
                            app.ui.tool_peek = None;
                            cx.notify();
                        }
                    }));
            }
            root = root.child(self.glass_tools(available, chrome, window, cx));
        }
        root = root.children(self.ui.motion.window_effect(window.viewport_size(), p));
        if self.show_new_profile_modal {
            root = root.child(self.render_new_profile_modal(p, window.viewport_size(), cx));
        } else if let Some(overlay) = self.render_file_overlay(window.viewport_size().height, p, cx)
        {
            root = root.child(overlay);
        } else if let Some((menu, position)) = &self.ui.menu {
            root =
                root.child(self.render_menu(menu, *position, window.viewport_size().height, p, cx));
        }
        if let Some(position) = self.text_editor.menu {
            root = root.child(self.render_menu(
                &Menu::Input,
                position,
                window.viewport_size().height,
                p,
                cx,
            ));
        }
        root
    }
}

impl RiftApp {
    fn listed_session(&self, tab: &WorkspaceTab) -> bool {
        !is_utility(tab) && !tab.is_transfer()
    }

    // The pinned navigation item owns one lazily created pair of file panes.
    // It is always reachable, even when ordinary session tabs overflow.
    fn show_transfers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_transfers();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn transfer_button(
        &self,
        compact: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let home = self.transfer_index().map(|index| &self.tabs[index]);
        let active =
            home.is_some_and(|t| self.active_tab().is_some_and(|current| current.id == t.id));
        let busy = self.has_running_transfer();
        let color = if active { p.accent } else { p.text_secondary };
        let mut label = self.shortcut_hint("transfers", "文件传输");
        if let Some(tab) = home {
            let title = tab.display_title();
            if title != "文件传输" {
                label.push('\n');
                label.push_str(&title);
            }
        }
        div()
            .id("show-transfers")
            .debug_selector(|| "show-transfers".into())
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.))
            .h(px(31.))
            .px(px(if compact { 6. } else { 9. }))
            .rounded(px(7.))
            .text_size(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .button_motion()
            .text_color(color)
            .tooltip(hint(label, p))
            .relative()
            .when_some(home.filter(|_| active), |s, tab| {
                s.child(self.ui.motion.navigation.marker(tab.id))
            })
            .when(!active, |s| s.hover(move |s| s.bg(p.bg_surface_alt)))
            .child(Icon::Transfer.draw(16., color))
            .when(!compact, |s| s.child("文件传输"))
            .when(busy, |s| s.child(dot(p.success)))
            .when(!active, |s| {
                s.drag_over::<files::TerminalPick>(move |s, _, _, _| s.bg(p.accent_soft))
                    .on_drop(cx.listener(move |app, pick: &files::TerminalPick, _, cx| {
                        app.send_to(pick, files::SendTarget::Transfers, cx);
                    }))
            })
            .on_click(cx.listener(|app, _, window, cx| app.show_transfers(window, cx)))
    }

    /// These two workspaces stay pinned in both navigation layouts.
    fn navigation_controls(
        &self,
        compact: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let library = self.active_tab.is_none();
        let color = if library { p.accent } else { p.text_secondary };
        div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(4.))
            .child(
                div()
                    .id("show-connections")
                    .debug_selector(|| "show-connections".into())
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(31.))
                    .px(px(if compact { 6. } else { 9. }))
                    .rounded(px(7.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(color)
                    .button_motion()
                    .relative()
                    .when(library, |s| s.child(self.ui.motion.navigation.marker(0)))
                    .when(!library, |s| s.hover(move |s| s.bg(p.bg_surface_alt)))
                    .tooltip(hint(self.shortcut_hint("library", "连接中心"), p))
                    .child(Icon::Library.draw(16., color))
                    .when(!compact, |s| s.child("连接中心"))
                    .on_click(cx.listener(|app, _, window, cx| app.show_library(window, cx))),
            )
            .child(self.transfer_button(compact, p, cx))
    }

    fn render_sidebar(
        &self,
        sidebar_width: f32,
        traffic_lights: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count = self.tabs.iter().filter(|t| self.listed_session(t)).count();
        div()
            .id("sidebar")
            .debug_selector(|| "sidebar".into())
            .w(px(sidebar_width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .px(px(8.))
            .bg(self.chrome_tint(p))
            .border_r_1()
            .border_color(p.border)
            .relative()
            .child(
                self.ui
                    .motion
                    .navigation
                    .underlay(p.accent_soft, 7., self.motion_enabled(cx)),
            )
            .child(
                div()
                    .h(px(BAR))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .when(traffic_lights, |s| s.pl(px(76.)))
                    .child(self.navigation_controls(traffic_lights || sidebar_width < 212., p, cx))
                    .child(
                        div()
                            .h_full()
                            .flex_1()
                            .when(self.ui.windows_caption, |s| {
                                s.window_control_area(gpui::WindowControlArea::Drag)
                            })
                            .when(traffic_lights, |s| {
                                s.on_mouse_down(MouseButton::Left, drag_titlebar)
                            }),
                    ),
            )
            .child(
                div()
                    .h(px(38.))
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .pl(px(10.))
                    .pr(px(3.))
                    .text_size(px(12.))
                    .text_color(p.text_muted)
                    .child(
                        div()
                            .id("show-sessions")
                            .debug_selector(|| "show-sessions".into())
                            .flex_1()
                            .child(format!("会话   {count}"))
                            .when(count > 0, |s| {
                                s.button_motion()
                                    .hover(move |s| s.text_color(p.text_primary))
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        app.return_to_session();
                                        cx.notify();
                                    }))
                            }),
                    )
                    .child(self.new_session_button(p, cx)),
            )
            .child(self.sessions(None, p, cx))
            .into_any_element()
    }

    fn new_session_button(
        &self,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        icon_button(
            "btn-new-session",
            Icon::Plus,
            self.shortcut_hint("new-session", "新建会话"),
            p,
            cx.listener(|this, _, window, cx| this.new_session(window, cx)),
        )
    }

    fn close_session_button(
        &self,
        idx: usize,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let id = self.tabs[idx].id;
        let active = self.active_tab == Some(idx);
        let animated = self.motion_enabled(cx);
        div()
            .id(SharedString::from(format!("tab-close-{id}")))
            .debug_selector(move || format!("tab-close-{id}"))
            .subtle_button()
            // The tab owns drag/reorder only when the press starts on its body.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .size(px(20.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .opacity(if active { 0.85 } else { 0.55 })
            .hover(move |s| {
                let s = s.opacity(1.);
                if animated { s } else { s.bg(p.bg_elevated) }
            })
            .on_click(cx.listener(move |app, _, _, cx| {
                cx.stop_propagation();
                if let Some(i) = app.tabs.iter().position(|t| t.id == id) {
                    app.close_tab_async(i, cx);
                }
            }))
            .child(Icon::Close.draw(15., p.text_secondary))
    }

    fn sessions(
        &self,
        tab_width: Option<Pixels>,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let horizontal = tab_width.is_some();
        let id = if horizontal {
            "workspace-tabs"
        } else {
            "session-list"
        };
        let list = div()
            .id(id)
            .debug_selector(move || id.into())
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .when(horizontal, |s| {
                s.h_full()
                    .flex_row()
                    .items_center()
                    .overflow_x_scroll()
                    .overflow_y_hidden()
                    .track_scroll(&self.ui.tab_scroll)
            })
            .when(!horizontal, |s| {
                s.flex_1()
                    .relative()
                    .left(px((18. * self.ui.motion.frame.sidebar).round()))
                    .opacity(1. - 0.4 * self.ui.motion.frame.sidebar.abs())
                    .flex_col()
                    .overflow_y_scroll()
                    .pb(px(8.))
                    .track_scroll(&self.ui.session_scroll)
            });
        // Number duplicate shell names independently of drag position.
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        let mut titles: Vec<_> = self
            .tabs
            .iter()
            .map(|tab| {
                let mut title = tab.display_title();
                let ordinal = counts.entry(title.clone()).or_default();
                *ordinal += 1;
                if *ordinal > 1 {
                    title = format!("{title}  {ordinal}");
                }
                title
            })
            .collect();
        let indices = self.navigation_indices(horizontal);
        let draggable = indices.len() > 1;
        let mut list = list.when(!horizontal, |s| self.draggable_list(s, cx));
        for (position, idx) in indices.into_iter().enumerate() {
            let tab = &self.tabs[idx];
            let id = tab.id;
            let (first, last) = self.panes.edges(id);
            let grouped = first != last;
            let active_group = grouped
                && self
                    .active_tab()
                    .is_some_and(|t| self.panes.together(id, t.id));
            let title = std::mem::take(&mut titles[idx]);
            let insert = self.ui.insertion.filter(|target| target.id == id);
            let active = Some(idx) == self.active_tab;
            let icon = match tab.kind {
                TabKind::NewSession { .. } => Icon::Search,
                TabKind::TerminalsManager => Icon::Settings,
                TabKind::PortForwards => Icon::Forward,
                _ if tab.remote().is_some() => Icon::Devices,
                _ => self.tab_glyph(tab),
            };
            let session = !is_utility(tab) && !matches!(tab.kind, TabKind::NewSession { .. });
            let drag_label = title.clone();
            let renaming = active && session && self.focused_target == FocusedTarget::TabName;
            let title_field = if renaming {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .h(px(25.))
                    .px(px(4.))
                    .rounded(px(4.))
                    .bg(p.bg_input)
                    .border_1()
                    .border_color(p.border_focus)
                    .on_mouse_down_out(cx.listener(move |app, _: &MouseDownEvent, _, cx| {
                        app.finish_tab_rename(id, true, cx)
                    }))
                    .child(self.render_row_input_box(
                        "tab-name-input",
                        FocusedTarget::TabName,
                        &self.ui.rename_input,
                        "会话名称",
                        p,
                        cx,
                    ))
                    .into_any_element()
            } else {
                let tab_label = title.clone();
                div()
                    .debug_selector(move || format!("tab-label-{tab_label}"))
                    .min_w(px(0.))
                    .flex_grow(1.)
                    .truncate()
                    .text_ellipsis_middle()
                    .child(title)
                    .into_any_element()
            };
            list = list.child(
                div()
                    .id(SharedString::from(format!("tab-select-{id}")))
                    .debug_selector(move || format!("tab-select-{id}"))
                    // The navigation underlay already animates tab selection.
                    // A second press effect here also lights up behind the ×.
                    .cursor_pointer()
                    .when(!horizontal, |s| s.flex_shrink_0())
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(5.))
                    .pr(px(11.))
                    .when(position > 0 && id == first, |s| {
                        if horizontal {
                            s.ml(px(3.))
                        } else {
                            s.mt(px(3.))
                        }
                    })
                    .when_some(tab_width, |s, max| {
                        s.min_w(px(if grouped { 92. } else { 115. }).min(max))
                            .max_w(max)
                            .h(px(31.))
                    })
                    .when(!horizontal, |s| s.w_full().h(px(36.)))
                    .when(!grouped, |s| s.rounded(px(7.)))
                    .when(grouped, |s| {
                        let ink = if active_group {
                            p.accent
                        } else {
                            p.text_secondary
                        };
                        s.bg(ink.opacity(if active_group { 0.085 } else { 0.05 }))
                            .border_color(ink.opacity(if active_group { 0.26 } else { 0.14 }))
                            .when(horizontal, |s| {
                                s.border_y_1()
                                    .when(id == first, |s| s.border_l_1().rounded_l(px(8.)))
                                    .when(id == last, |s| s.border_r_1().rounded_r(px(8.)))
                            })
                            .when(!horizontal, |s| {
                                s.border_x_1()
                                    .when(id == first, |s| s.border_t_1().rounded_t(px(8.)))
                                    .when(id == last, |s| s.border_b_1().rounded_b(px(8.)))
                            })
                            .when(id != first, |s| {
                                s.child(
                                    div()
                                        .absolute()
                                        .bg(ink.opacity(0.26))
                                        .when(horizontal, |line| {
                                            line.left_0().top(px(7.)).bottom(px(7.)).w(px(1.))
                                        })
                                        .when(!horizontal, |line| {
                                            line.top_0().left(px(10.)).right(px(10.)).h(px(1.))
                                        }),
                                )
                            })
                    })
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .relative()
                    .when(active, |s| s.child(self.ui.motion.navigation.marker(id)))
                    .when(!active, |s| {
                        s.hover(move |h| h.bg(p.bg_surface_alt).text_color(p.text_primary))
                    })
                    .when(renaming && horizontal, |s| {
                        s.w(px(260.).min(tab_width.unwrap_or(px(190.))))
                    })
                    .when(session && !renaming, |s| {
                        s.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |app, e: &MouseDownEvent, window, cx| {
                                window.focus(&app.focus_handle, cx);
                                let at = if horizontal {
                                    point(e.position.x, px(BAR))
                                } else {
                                    e.position
                                };
                                app.open_menu(Menu::Session(id), at);
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                    })
                    .when(draggable && !renaming, |s| {
                        self.draggable_session(s, id, drag_label, icon, p)
                    })
                    .when(session && !active, |s| {
                        s.drag_over::<files::TerminalPick>(move |s, _, _, _| {
                            s.bg(p.accent_soft)
                                .text_color(p.accent)
                                .border_1()
                                .border_color(p.accent)
                        })
                        .on_drop(cx.listener(
                            move |app, file: &files::TerminalPick, _, cx| {
                                app.send_to(file, files::SendTarget::Session(id), cx);
                            },
                        ))
                    })
                    .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                        if renaming {
                            return;
                        }
                        if !active_group || active || !this.focus_terminal_pane(id, window, cx) {
                            this.select_tab(idx);
                        }
                        window.focus(&this.focus_handle, cx);
                        if session && e.click_count() >= 2 {
                            this.start_tab_rename();
                        }
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, _, cx| {
                            this.close_tab_async(idx, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(self.close_session_button(idx, p, cx))
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .debug_selector(move || format!("tab-icon-{id}"))
                            .child(icon.draw(16., if active { p.accent } else { p.text_muted })),
                    )
                    .child(title_field)
                    .when_some(insert, |s, target| {
                        s.child(
                            div()
                                .absolute()
                                .rounded_full()
                                .bg(p.accent)
                                .debug_selector(move || format!("tab-insert-{id}"))
                                .when(horizontal, |s| {
                                    s.w(px(2.))
                                        .top(px(2.))
                                        .bottom(px(2.))
                                        .when(target.after, |s| s.right_0())
                                        .when(!target.after, |s| s.left_0())
                                })
                                .when(!horizontal, |s| {
                                    s.h(px(2.))
                                        .left(px(2.))
                                        .right(px(2.))
                                        .when(target.after, |s| s.bottom_0())
                                        .when(!target.after, |s| s.top_0())
                                }),
                        )
                    }),
            );
        }
        list.into_any_element()
    }

    pub(super) fn transfer_list_open(&self) -> bool {
        matches!(self.ui.menu, Some((Menu::Transfers, _)))
    }

    pub(super) fn show_transfer_list(&mut self, x: Pixels) {
        self.open_menu(Menu::Transfers, point(x, px(BAR - 4.)));
    }

    fn render_tab_strip(
        &self,
        p: ThemePalette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let horizontal = self.sidebar_collapsed();
        let compact = window.viewport_size().width < px(850.);
        let viewport = f32::from(window.viewport_size().width);
        let native_strip = self.ui.unified_titlebar && !window.is_fullscreen();
        let windows = self.ui.windows_caption && !window.is_fullscreen();
        let viewport = viewport - if windows { caption::WIDTH } else { 0. };
        let compact = compact || viewport < 850.;
        let inset = if native_strip && horizontal { 84. } else { 8. };
        // Keep even a long active label's close button reachable next to
        // the native traffic lights and the non-scrolling toolbar controls.
        let edits = self.remote_edit_status(p);
        let extra = if edits.is_none() {
            0.
        } else if compact {
            34.
        } else {
            108.
        };
        let narrow_nav = viewport < 680.;
        // Use each title's natural width first. Only the available strip
        // and its neighbours may shrink it, down to a scrollable minimum.
        let tab_width =
            px((viewport - inset - if narrow_nav { 168. } else { 266. } - extra).max(88.));
        let mut strip = div()
            .id("workspace-titlebar")
            .debug_selector(|| "workspace-titlebar".into())
            .h(px(BAR))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(4.))
            .pl(px(inset))
            .pr(px(if windows { 0. } else { 10. }))
            .bg(
                if self.settings.settings().window_material == WindowMaterial::FrostedChrome {
                    self.chrome_tint(p)
                } else {
                    self.pane_tint(p.bg_window)
                },
            )
            .when(horizontal, |s| {
                self.draggable_list(s, cx)
                    .child(self.ui.motion.navigation.underlay(
                        p.accent_soft,
                        7.,
                        self.motion_enabled(cx),
                    ))
                    .child(self.navigation_controls(narrow_nav, p, cx))
                    .when(
                        self.tabs.iter().enumerate().any(|(i, tab)| {
                            self.listed_session(tab)
                                || (is_utility(tab) && self.active_tab == Some(i))
                        }),
                        |s| s.child(self.sessions(Some(tab_width), p, cx)),
                    )
                    .child(self.new_session_button(p, cx))
            })
            .when(!horizontal, |s| {
                let Some(tab) = self.active_tab() else {
                    return s;
                };
                if is_utility(tab) {
                    let id = tab.id;
                    let index = self.active_tab.unwrap();
                    return s.child(
                        div()
                            .id(SharedString::from(format!("tab-close-{id}")))
                            .debug_selector(move || format!("tab-close-{id}"))
                            .h(px(29.))
                            .px(px(8.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .button_motion()
                            .text_size(px(12.))
                            .text_color(p.text_secondary)
                            .hover(move |s| s.bg(p.bg_surface_alt))
                            .child(Icon::Back.draw(15., p.text_secondary))
                            .child("返回")
                            .on_click(cx.listener(move |app, _, _, cx| {
                                let last = app.ui.last_session;
                                app.close_tab_async(index, cx);
                                if let Some(i) = app.tabs.iter().position(|t| Some(t.id) == last) {
                                    app.select_tab(i);
                                }
                                cx.notify();
                            })),
                    );
                }
                if tab.is_transfer() {
                    return s;
                }
                let (glyph, context) = if let Some(profile) = tab
                    .source_profile
                    .as_ref()
                    .filter(|p| p.kind() == ProtocolKind::Ssh)
                {
                    let address = profile_subtitle(profile).unwrap_or_default();
                    if tab.title.contains(&address) {
                        return s;
                    }
                    (self.tab_glyph(tab), address)
                } else if let TabKind::LocalTerminal { config, .. } = &tab.kind {
                    let cwd = self
                        .file_ui
                        .shell_directory
                        .as_ref()
                        .filter(|(id, _)| *id == tab.id)
                        .map(|(_, path)| path.clone())
                        .or_else(|| config.working_dir.as_ref().map(|p| p.display().to_string()));
                    let Some(path) = cwd else { return s };
                    let display = std::env::var_os("HOME")
                        .and_then(|home| {
                            std::path::Path::new(&path)
                                .strip_prefix(home)
                                .ok()
                                .map(|relative| {
                                    if relative.as_os_str().is_empty() {
                                        "~".into()
                                    } else {
                                        format!("~/{}", relative.display())
                                    }
                                })
                        })
                        .unwrap_or(path);
                    (Icon::Folder, display)
                } else {
                    return s;
                };
                s.child(
                    div()
                        .id("session-context")
                        .debug_selector(|| "session-context".into())
                        .flex()
                        .items_center()
                        .h_full()
                        .min_w(px(0.))
                        .pl(px(9.))
                        .gap(px(7.))
                        .text_size(px(12.))
                        .text_color(p.text_muted)
                        .when(native_strip, |s| {
                            s.on_mouse_down(MouseButton::Left, drag_titlebar)
                        })
                        .when(windows, |s| {
                            s.window_control_area(gpui::WindowControlArea::Drag)
                        })
                        .child(glyph.draw(15., p.text_muted))
                        .child(div().min_w(px(0.)).truncate().child(context)),
                )
            })
            .child(
                div()
                    .id("titlebar-drag-area")
                    .debug_selector(|| "titlebar-drag-area".into())
                    .track_scroll(&self.ui.tab_tail)
                    .when(windows, |s| {
                        s.window_control_area(gpui::WindowControlArea::Drag)
                    })
                    .min_w(px(if native_strip || windows { 24. } else { 0. }))
                    .flex_1()
                    .h_full()
                    .when(native_strip, |s| {
                        s.on_mouse_down(MouseButton::Left, drag_titlebar)
                    }),
            );

        if self.active_tab().is_some_and(WorkspaceTab::is_transfer) || self.has_running_transfer() {
            strip = strip.child(self.transfer_list_button(p, cx));
        }

        if let Some((key, label, color, count)) = edits {
            strip = strip.child(
                div()
                    .id("remote-edits")
                    .debug_selector(|| "remote-edits".into())
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .h(px(28.))
                    .px(px(7.))
                    .button_motion()
                    .text_size(px(12.))
                    .text_color(color)
                    .hover(move |s| s.bg(p.bg_elevated))
                    .when(matches!(self.ui.menu, Some((Menu::Edits, _))), |s| {
                        s.bg(p.bg_surface_alt)
                    })
                    .tooltip(hint(format!("远程编辑  ·  {count} 个文件  ·  {label}"), p))
                    .child(
                        div()
                            .debug_selector(move || format!("edits-{key}"))
                            .child(Icon::Edit.draw(15., color)),
                    )
                    .when(!compact, |s| s.child(label).child(count.to_string()))
                    .on_click(cx.listener(|app, event: &ClickEvent, _, cx| {
                        app.clear_edit_confirm();
                        app.open_menu(
                            Menu::Edits,
                            point(event.position().x + px(14.), px(BAR - 4.)),
                        );
                        cx.notify();
                    })),
            );
        }

        if let Some(tab) = self.active_tab()
            && matches!(tab.kind, TabKind::LocalTerminal { .. })
        {
            if self.devices_connected() && tab.remote().is_none() {
                strip = strip.child(
                    icon_button(
                        "terminal-sharing",
                        Icon::Devices,
                        "管理终端共享",
                        p,
                        cx.listener(|app, _, window, cx| app.show_devices(window, cx)),
                    )
                    .rounded_full(),
                );
            }
            strip = strip.child(self.terminal_file_controls(tab, viewport, p, cx));
        }
        strip
            .relative()
            .when(windows, |s| {
                s.child(caption::controls(p, window.is_maximized()))
            })
            .when(native_strip, |s| {
                s.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(7.))
                        .on_mouse_down(MouseButton::Left, drag_titlebar),
                )
            })
            .into_any_element()
    }

    fn render_status_bar(&self, p: ThemePalette) -> AnyElement {
        div()
            .h(px(STATUS_HEIGHT))
            .bg(self.chrome_tint(p))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(16.))
            .px(px(16.))
            .border_t_1()
            .border_color(p.border)
            .text_size(px(12.))
            .text_color(p.text_muted)
            .child(
                div()
                    .min_w(px(0.))
                    .flex_1()
                    .truncate()
                    .child(self.status_message.clone()),
            )
            .child(
                div()
                    .debug_selector(|| "status-bar-summary".to_owned())
                    .flex_shrink_0()
                    .child(format!(
                        "{} 个会话",
                        self.tabs.iter().filter(|t| self.listed_session(t)).count()
                    )),
            )
            .into_any_element()
    }

    fn render_menu(
        &self,
        menu: &Menu,
        position: Point<Pixels>,
        height: Pixels,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let overlay = div()
            .id("workspace-overlay")
            .debug_selector(|| "workspace-overlay".into())
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.text_editor.menu.take().is_none() {
                        this.restore_workspace_focus();
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    if this.text_editor.menu.take().is_none() {
                        this.restore_workspace_focus();
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            );
        let panel = div()
            .id("workspace-popup")
            .debug_selector(|| "workspace-popup".into())
            .flex()
            .flex_col()
            .bg(p.bg_surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .rounded(px(10.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let row = |id: SharedString, icon: Icon, label: &'static str| {
            div()
                .id(id.clone())
                .debug_selector(move || id.to_string())
                .flex()
                .items_center()
                .h(px(30.))
                .flex_shrink_0()
                .gap(px(9.))
                .px(px(9.))
                .button_motion()
                .rounded(px(5.))
                .text_color(p.text_primary)
                .hover(move |s| s.bg(p.bg_elevated))
                .child(icon.draw(
                    15.,
                    if matches!(icon, Icon::Trash) {
                        p.danger
                    } else {
                        p.text_secondary
                    },
                ))
                .child(div().flex_1().child(label))
        };
        let mut menu_body = panel.w(px(186.)).p(px(5.)).gap(px(1.));
        match menu {
            Menu::Input => {
                for (id, label, icon, action) in [
                    ("input-cut", "剪切", Icon::Cut, EditAction::Cut),
                    ("input-copy", "复制", Icon::Copy, EditAction::Copy),
                    ("input-paste", "粘贴", Icon::Paste, EditAction::Paste),
                    (
                        "input-select-all",
                        "全选",
                        Icon::SelectAll,
                        EditAction::SelectAll,
                    ),
                ] {
                    let copy = matches!(action, EditAction::Cut | EditAction::Copy);
                    if copy && self.focused_target.is_secret() {
                        continue;
                    }
                    let item = row(id.into(), icon, label);
                    menu_body = menu_body.child(if copy && !self.can_copy_input() {
                        item.opacity(0.42)
                    } else {
                        item.on_click(cx.listener(move |app, _, window, cx| {
                            app.edit_action(action, window, cx);
                        }))
                    });
                }
            }
            Menu::Groups => {
                menu_body = self.groups_popup(menu_body, height, p, cx);
            }
            Menu::Protocol {
                include_groups,
                include_layout,
            } => {
                if *include_layout {
                    let list = self.settings.settings().connection_list_view;
                    let (icon, title) = if list {
                        (Icon::Grid, "卡片视图")
                    } else {
                        (Icon::List, "列表视图")
                    };
                    menu_body =
                        menu_body.child(row("library-switch-view".into(), icon, title).on_click(
                            cx.listener(move |app, _, _, cx| {
                                app.settings.settings_mut().connection_list_view = !list;
                                app.reset_library_cursor();
                                app.persist_settings();
                                app.restore_workspace_focus();
                                cx.notify();
                            }),
                        ));
                }
                if *include_groups {
                    menu_body = menu_body.child(
                        row("group-menu".into(), Icon::Folder, "分组")
                            .child(Icon::Chevron.draw(14., p.text_muted))
                            .on_click(cx.listener(|app, _, window, cx| {
                                if let Some((menu, _)) = &mut app.ui.menu {
                                    *menu = Menu::Groups;
                                }
                                app.start_group_menu(window, cx);
                            })),
                    );
                }
                let filters = std::iter::once((ProtocolFilter::All, "全部协议", Icon::Filter))
                    .chain(
                        ProtocolKind::ALL
                            .iter()
                            .filter(|&&kind| {
                                kind != ProtocolKind::Sftp
                                    || self.store.profiles().iter().any(|p| p.kind() == kind)
                            })
                            .map(|&kind| {
                                (
                                    ProtocolFilter::Only(kind),
                                    kind.display_name(),
                                    Icon::protocol(kind),
                                )
                            }),
                    );
                for (filter, label, icon) in filters {
                    let id: SharedString = format!(
                        "filter-{}",
                        filter.as_option().map_or("all", |kind| kind.scheme())
                    )
                    .into();
                    menu_body = menu_body.child(
                        row(id, icon, label)
                            .when(self.filter == filter, |s| {
                                s.text_color(p.accent)
                                    .child(Icon::Check.draw(16., p.accent))
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_filter(filter);
                                this.restore_workspace_focus();
                                cx.notify();
                            })),
                    );
                }
            }
            Menu::Session(id) => {
                let id = *id;
                let duplicate = self
                    .tabs
                    .iter()
                    .any(|tab| tab.id == id && tab.remote().is_none());
                if self.panes.split(id) {
                    menu_body = menu_body.child(
                        row("tab-menu-detach".into(), Icon::Expand, "退出分栏").on_click(
                            cx.listener(move |app, _, window, cx| {
                                app.restore_workspace_focus();
                                app.detach_pane(id, window, cx);
                            }),
                        ),
                    );
                }
                for (action, name, icon, label) in [
                    (
                        tabs::Action::Duplicate,
                        "duplicate",
                        Icon::Duplicate,
                        "复制会话",
                    ),
                    (tabs::Action::Rename, "rename", Icon::Edit, "重命名"),
                    (tabs::Action::Close, "close", Icon::Close, "关闭"),
                ] {
                    if matches!(action, tabs::Action::Duplicate) && !duplicate {
                        continue;
                    }
                    menu_body = menu_body.child(
                        row(format!("tab-menu-{name}").into(), icon, label).on_click(cx.listener(
                            move |app, _, window, cx| {
                                app.session_action(id, action, window, cx);
                            },
                        )),
                    );
                }
            }
            Menu::Details(id) => {
                return overlay
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(18.))
                    .bg(gpui::rgba(0x06070b66))
                    .when_some(self.store.get(id), |s, profile| {
                        s.child(self.profile_details(profile, height, p, cx))
                    })
                    .into_any_element();
            }
            Menu::Profile(id) => {
                let details = id.clone();
                let edit = id.clone();
                let delete = id.clone();
                let pin = id.clone();
                let copy = id.clone();
                let duplicate = id.clone();
                let pinned = self.settings.settings().pinned_profiles.contains(id);
                if let Some(profile) = self.store.get(id)
                    && matches!(
                        profile.kind(),
                        ProtocolKind::LocalTerminal | ProtocolKind::Ssh
                    )
                    && self.library_session(profile).is_some()
                {
                    let key = id.clone();
                    menu_body = menu_body.child(
                        row(format!("another-{id}").into(), Icon::Plus, "新建会话").on_click(
                            cx.listener(move |app, _, _, cx| {
                                app.restore_workspace_focus();
                                app.open_saved_profile_async(&key, cx);
                            }),
                        ),
                    );
                }
                menu_body = menu_body
                    .child(
                        row(
                            format!("pin-{id}").into(),
                            Icon::Pin,
                            if pinned {
                                "取消置顶"
                            } else {
                                "置顶连接"
                            },
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.toggle_pin(&pin);
                            app.restore_workspace_focus();
                            cx.notify();
                        })),
                    )
                    .child(
                        row(format!("copy-address-{id}").into(), Icon::Copy, "复制地址").on_click(
                            cx.listener(move |app, _, _, cx| {
                                if let Some(profile) = app.store.get(&copy) {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        library::connection_address(profile),
                                    ));
                                }
                                app.restore_workspace_focus();
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        row(
                            format!("duplicate-{id}").into(),
                            Icon::Duplicate,
                            "复制连接",
                        )
                        .on_click(cx.listener(
                            move |app, _, window, cx| {
                                app.duplicate_profile(&duplicate);
                                window.focus(&app.focus_handle, cx);
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        row(format!("details-{id}").into(), Icon::Info, "详细信息").on_click(
                            cx.listener(move |app, _, _, cx| {
                                app.ui.menu = Some((Menu::Details(details.clone()), position));
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        row(format!("edit-{id}").into(), Icon::Edit, "编辑连接").on_click(
                            cx.listener(move |this, _, window, cx| {
                                this.open_edit_profile(&edit);
                                window.focus(&this.focus_handle, cx);
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        row(format!("del-{id}").into(), Icon::Trash, "删除连接")
                            .text_color(p.danger)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ui.menu = Some((Menu::Delete(delete.clone()), position));
                                cx.notify();
                            })),
                    );
            }
            Menu::Delete(id) => {
                let delete = id.clone();
                let name = self
                    .store
                    .get(id)
                    .map(|profile| profile.name.clone())
                    .unwrap_or_default();
                menu_body = menu_body
                    .w(px(242.))
                    .p(px(12.))
                    .gap(px(12.))
                    .child(
                        div()
                            .max_w_full()
                            .truncate()
                            .child(format!("删除连接“{name}”？")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(6.))
                            .child(action_button(
                                "cancel-profile-delete",
                                "取消",
                                false,
                                p,
                                cx.listener(|this, _, _, cx| {
                                    this.restore_workspace_focus();
                                    cx.notify();
                                }),
                            ))
                            .child(action_button(
                                "confirm-profile-delete",
                                "删除",
                                true,
                                ThemePalette {
                                    accent: p.danger,
                                    border_focus: p.danger,
                                    ..p
                                },
                                cx.listener(move |this, _, _, cx| {
                                    this.delete_profile(&delete);
                                    this.restore_workspace_focus();
                                    cx.notify();
                                }),
                            )),
                    );
            }
            Menu::Transfers => {
                menu_body = menu_body
                    .w(px(452.))
                    .p(px(0.))
                    .max_h(height - px(BAR + 12.))
                    .child(self.transfer_list(height - px(BAR + 12.), p, cx));
            }
            Menu::Edits => {
                menu_body = menu_body
                    .w(px(386.))
                    .max_h(height - px(BAR + 8.))
                    .p(px(0.))
                    .overflow_y_scroll()
                    .child(self.edit_list(p, cx));
            }
            Menu::Terminal => {
                menu_body = menu_body
                    .w(px(206.))
                    .max_h(height - px(BAR + 8.))
                    .overflow_y_scroll();
                if matches!(
                    self.active_tab().map(|t| &t.kind),
                    Some(TabKind::LocalTerminal { .. })
                ) {
                    menu_body =
                        menu_body
                            .child(
                                row("term-ctrl-c".into(), Icon::Stop, "中断进程")
                                    .child(keycap("Ctrl C", p))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.restore_workspace_focus();
                                        this.write_terminal_input(&[3]);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                row("term-copy-output".into(), Icon::Copy, "复制当前输出")
                                    .on_click(cx.listener(|app, _, _, cx| {
                                        if let Some(TabKind::LocalTerminal { session, .. }) =
                                            app.active_tab().map(|t| &t.kind)
                                            && let Ok(text) = session.read_text(None)
                                            && !text.is_empty()
                                        {
                                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                                text,
                                            ));
                                        }
                                        app.restore_workspace_focus();
                                        cx.notify();
                                    })),
                            )
                            .when(
                                self.active_tab().is_some_and(|tab| tab.remote().is_none()),
                                |s| {
                                    s.child(row("term-clear".into(), Icon::Clear, "清屏").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            if let Some(tab) = this.active_tab() {
                                                tab.clear_terminal();
                                            }
                                            this.restore_workspace_focus();
                                            cx.notify();
                                        }),
                                    ))
                                    .child(
                                        row("term-restart".into(), Icon::Restart, "重启会话")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.restore_workspace_focus();
                                                this.restart_active_terminal(cx);
                                            })),
                                    )
                                },
                            );
                }
            }
        }
        let popup = match menu {
            Menu::Profile(_) => anchored()
                .anchor(Anchor::TopLeft)
                .attach(
                    gpui::Bounds::new(position, gpui::Size::default()),
                    Anchor::BottomRight,
                )
                .offset(point(px(5.), px(3.))),
            Menu::Terminal | Menu::Input | Menu::Session(_) => {
                anchored().position(position).anchor(Anchor::TopLeft)
            }
            _ => anchored().position(position).anchor(Anchor::TopRight),
        };
        overlay
            .child(popup.snap_to_window_with_margin(px(8.)).child(self.present(
                menu_body,
                "workspace-menu-in",
                -5.,
                cx,
            )))
            .into_any_element()
    }
}

impl RiftApp {
    pub(super) fn render_terminal_footer(
        &self,
        tab: &WorkspaceTab,
        screen: &rift_core::TerminalSnapshot,
        shell: &str,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.chrome_palette(p);
        let shell = std::path::Path::new(shell)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(shell);
        let label = if !screen.alive {
            format!(
                "会话已结束   {}",
                screen.exit_status.as_deref().unwrap_or_default()
            )
        } else if let Some(remote) = tab.remote() {
            remote.status().label()
        } else if tab.protocol() == ProtocolKind::Ssh {
            if let Some(warning) = self.file_ui.ssh_warning.get(&tab.id) {
                warning.clone()
            } else if tab.ssh_session().is_some() {
                "SSH 已连接".into()
            } else {
                "SSH 正在连接…".into()
            }
        } else {
            shell.to_string()
        };
        let split = self.panes.split(tab.id);
        let active = self.active_tab().is_some_and(|t| t.id == tab.id);
        let compact = width < 340.;
        let id = tab.id;
        let label = if split
            && screen.alive
            && tab.remote().is_none()
            && !self.file_ui.ssh_warning.contains_key(&tab.id)
            && (tab.protocol() != ProtocolKind::Ssh || tab.ssh_session().is_some())
        {
            tab.display_title()
        } else {
            label
        };
        let mut bar = div()
            .h(px(TERMINAL_FOOTER))
            .flex_shrink_0()
            .flex()
            .items_center()
            .px(px(if compact { 6. } else { 14. }))
            .gap(px(if compact { 4. } else { 10. }))
            .bg(self.pane_tint(p.bg_terminal))
            .text_color(p.text_muted)
            .text_size(px(11.5))
            .child(dot(if screen.alive { p.success } else { p.warning }))
            .child(
                div()
                    .max_w(gpui::relative(if screen.alive { 0.45 } else { 0.76 }))
                    .truncate()
                    .text_color(p.text_secondary)
                    .when(!active, |s| {
                        s.cursor_pointer().on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |app, _, window, cx| {
                                app.focus_terminal_pane(id, window, cx);
                            }),
                        )
                    })
                    .child(label),
            );
        if split {
            bar = bar.child(
                icon_button(
                    format!("detach-pane-{id}"),
                    Icon::Expand,
                    "退出分栏",
                    p,
                    cx.listener(move |app, _, window, cx| app.detach_pane(id, window, cx)),
                )
                .size(px(21.)),
            );
        }
        if !active {
            return bar
                .child(div().flex_1())
                .child(format!("{} × {}", screen.cols, screen.rows))
                .into_any_element();
        }
        if screen.scrollback_offset > 0 {
            bar = bar.child(
                div()
                    .flex_shrink_0()
                    .text_color(p.accent)
                    .child(format!("历史记录   ↑ {}", screen.scrollback_offset)),
            );
        }
        if screen.alive
            && let Some(share) = tab.share()
        {
            let count = share.viewers();
            let id = tab.id;
            let level = if share.info().writable {
                "共享 · 可输入"
            } else {
                "共享 · 只读"
            };
            bar = bar.child(
                div()
                    .id("end-remote-share")
                    .debug_selector(|| "end-remote-share".into())
                    .flex_shrink_0()
                    .flex()
                    .gap(px(5.))
                    .items_center()
                    .rounded_full()
                    .px(px(7.))
                    .py(px(2.))
                    .button_motion()
                    .bg(p.accent_soft)
                    .text_color(p.accent)
                    .child(Icon::Devices.draw(13., p.accent))
                    .child(format!("{level} · {count}"))
                    .child(Icon::Close.draw(11., p.accent))
                    .tooltip(hint("停止共享，不会关闭本机终端", p))
                    .on_click(cx.listener(move |app, _, _, cx| app.set_share(id, None, cx))),
            );
        }
        if !screen.alive && tab.remote().is_none() {
            bar = bar.child(
                div()
                    .id("restart-ended")
                    .button_motion()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_color(p.accent)
                    .child(Icon::Restart.draw(14., p.accent))
                    .child("重新连接")
                    .on_click(cx.listener(|this, _, _, cx| this.restart_active_terminal(cx))),
            );
        }
        let alert = self.status_message.contains("失败")
            || self.status_message.contains("未接收")
            || self.status_message.contains("无法")
            || self.status_message.contains("无效");
        #[cfg(unix)]
        if let access @ (rift_core::ControlAccess::ReadOnly | rift_core::ControlAccess::ReadWrite) =
            self.control.access()
        {
            let write = access == rift_core::ControlAccess::ReadWrite;
            bar = bar.child(
                div()
                    .id("control-indicator")
                    .debug_selector(|| "control-indicator".into())
                    .button_motion()
                    .text_color(if write { p.warning } else { p.text_secondary })
                    .tooltip(hint("本机终端控制已开启，点击管理访问权限", p))
                    .child(if write {
                        "本机读写"
                    } else {
                        "本机只读"
                    })
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.open_terminals_manager_tab();
                        cx.notify();
                    })),
            );
        }
        // Keyboard-only draft entry shares the status line. A draft never
        // occupies a terminal row or sends a resize event to the remote host.
        if self.focused_target == FocusedTarget::TerminalCommand
            && let TabKind::LocalTerminal { command_input, .. } = &tab.kind
        {
            let shift = self.ui.motion.frame.command.abs();
            let draft = div()
                .debug_selector(|| "command-draft".into())
                .flex()
                .flex_1()
                .min_w(px(0.))
                .items_center()
                .h(px(25.))
                .pl(px(7.))
                .pr(px(2.))
                .gap(px(6.))
                .rounded(px(8.))
                .bg(p.bg_surface_alt)
                .relative()
                .top(px(shift * 6.))
                .opacity(1. - shift * 0.48)
                .child(Icon::Mark.draw(15., p.accent))
                .child(self.render_row_input_box(
                    "term-command-input",
                    FocusedTarget::TerminalCommand,
                    command_input,
                    "输入命令后按回车执行",
                    p,
                    cx,
                ))
                .child(
                    icon_button(
                        "term-send",
                        Icon::Return,
                        "执行    Enter",
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.send_active_terminal_command(None);
                            cx.notify();
                        }),
                    )
                    .size(px(21.)),
                )
                .child(
                    icon_button(
                        "close-command",
                        Icon::Close,
                        "收起命令栏    Esc",
                        p,
                        cx.listener(|this, _, window, cx| this.toggle_command_input(window, cx)),
                    )
                    .size(px(21.)),
                );
            return bar.child(draft).into_any_element();
        }
        bar.child(
            div()
                .id("terminal-message")
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_color(p.danger)
                .when(alert, |s| {
                    s.debug_selector(|| "terminal-alert".into())
                        .text_ellipsis_middle()
                        .tooltip(hint(self.status_message.clone(), p))
                        .child(
                            self.status_message
                                .lines()
                                .next()
                                .unwrap_or_default()
                                .to_owned(),
                        )
                })
                .when(!alert && !self.terminal_preedit().is_empty(), |s| {
                    s.text_color(p.accent)
                        .debug_selector(|| "terminal-ime-hint".into())
                        .child("输入法选字中，回车确认文字")
                })
                .when(!alert && self.terminal_preedit().is_empty(), |s| {
                    if let Some(hint) = self.terminal_gesture_hint(cx) {
                        s.debug_selector(|| "terminal-paths-hint".into())
                            .text_color(p.accent)
                            .child(hint)
                    } else {
                        s
                    }
                }),
        )
        .child(
            div()
                .debug_selector(|| "status-bar-summary".into())
                .flex_shrink_0()
                .child(format!("{} × {}", screen.cols, screen.rows)),
        )
        .into_any_element()
    }
}

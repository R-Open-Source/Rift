//! A lightweight session picker. No shell is spawned until the user picks
//! a connection. Open tabs and recent connections use stable ids.
use super::*;
use rift_core::{ConnectionSearch, SearchRank};

#[derive(Default)]
pub(super) struct Picker {
    query: String,
    selected: Option<usize>,
    scroll: ScrollHandle,
    error: Option<String>,
}

#[derive(Clone)]
enum Target {
    Tab(u64, Option<usize>),
    Profile(String),
    Local,
    Quick,
}

struct Choice {
    rank: SearchRank,
    section: &'static str,
    target: Target,
    kind: ProtocolKind,
    title: String,
    detail: String,
}

impl Choice {
    fn id(&self) -> String {
        match &self.target {
            Target::Tab(id, _) => format!("session-tab-{id}"),
            Target::Profile(id) => format!("session-profile-{id}"),
            Target::Local => "session-local".into(),
            Target::Quick => "session-quick".into(),
        }
    }
}

impl RiftApp {
    pub(in crate::app) fn workspace_input(&mut self) -> Option<&mut String> {
        match self.focused_target {
            FocusedTarget::SessionSearch => Some(&mut self.ui.picker.query),
            FocusedTarget::TabName => Some(&mut self.ui.rename_input),
            _ => None,
        }
    }

    pub(super) fn showing_picker(&self) -> bool {
        self.active_tab()
            .is_some_and(|tab| matches!(tab.kind, TabKind::NewSession { .. }))
    }

    pub(in crate::app) fn remember_profile(&mut self, profile: &ConnectionProfile) {
        if !self
            .store
            .get(&profile.id)
            .is_some_and(|saved| saved.config == profile.config)
        {
            return;
        }
        let recent = &mut self.settings.settings_mut().recent_profiles;
        if recent.first() == Some(&profile.id) {
            return;
        }
        recent.retain(|id| *id != profile.id && self.store.get(id).is_some());
        recent.insert(0, profile.id.clone());
        recent.truncate(30);
        self.persist_settings();
    }

    pub(in crate::app) fn reset_session_cursor(&mut self) {
        self.ui.picker.selected = None;
        self.ui.picker.error = None;
        self.ui.picker.scroll.set_offset(Default::default());
    }

    pub(in crate::app) fn clear_session_search(&mut self) {
        self.ui.picker.query.clear();
        self.reset_session_cursor();
    }

    pub(super) fn focus_session_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focused_target = FocusedTarget::SessionSearch;
        window.focus(&self.focus_handle, cx);
        self.sync_text_editor();
        self.text_editor.select_all();
        cx.notify();
    }

    pub(super) fn new_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.active_tab().map(|t| t.id);
        if !self.showing_picker() {
            self.ui.resume_command =
                previous.filter(|_| self.focused_target == FocusedTarget::TerminalCommand);
        }
        let index = if let Some(index) = self
            .tabs
            .iter()
            .position(|t| matches!(t.kind, TabKind::NewSession { .. }))
        {
            if self.active_tab != Some(index) {
                self.tabs[index].kind = TabKind::NewSession { previous };
            }
            index
        } else {
            self.clear_session_search();
            let id = self.alloc_tab_id();
            self.tabs.push(WorkspaceTab::new_session(id, previous));
            self.tabs.len() - 1
        };
        self.select_tab(index);
        self.focus_session_search(window, cx);
    }

    pub(super) fn start_tab_rename(&mut self) {
        let Some(tab) = self.active_tab() else { return };
        if is_utility(tab) || tab.is_transfer() || self.showing_picker() {
            return;
        }
        self.ui.rename_input = tab.display_title();
        self.focused_target = FocusedTarget::TabName;
        self.sync_text_editor();
        self.text_editor.select_all();
    }

    pub(super) fn finish_tab_rename(&mut self, id: u64, commit: bool, cx: &mut Context<Self>) {
        if self.focused_target != FocusedTarget::TabName
            || !self.active_tab().is_some_and(|t| t.id == id)
        {
            return;
        }
        let input = std::mem::take(&mut self.ui.rename_input);
        if commit && let Some(tab) = self.active_tab_mut() {
            let title = input.trim().replace(char::is_control, " ");
            if title != tab.display_title() {
                tab.alias = (!title.is_empty()).then_some(title);
            }
        }
        self.restore_workspace_focus();
        self.sync_text_editor();
        cx.notify();
    }

    fn session_choices(&self) -> Vec<Choice> {
        let query = self.ui.picker.query.trim();
        let search = ConnectionSearch::new(query);
        // Once the user supplies a complete IP destination, Enter must not
        // connect to a different account or an address sharing its prefix.
        let explicit = query
            .contains('@')
            .then(|| {
                let uri = if query.contains("://") {
                    query.to_owned()
                } else {
                    format!("ssh://{query}")
                };
                let ConnectionConfig::Ssh(ssh) = parse_quick_uri(&uri).ok()?.config else {
                    return None;
                };
                let ip = ssh.host.parse::<std::net::IpAddr>().ok()?;
                Some((ssh.username, ip, ssh.port))
            })
            .flatten();
        let intended = |profile: &ConnectionProfile| {
            explicit.as_ref().is_none_or(|(name,ip,port)| {
                matches!(&profile.config, ConnectionConfig::Ssh(ssh)
                    if ssh.username == *name && ssh.host.parse().ok() == Some(*ip) && ssh.port == *port)
            })
        };
        let mut choices = Vec::new();
        let prefs = self.settings.settings();
        let mut profiles: Vec<_> = self
            .store
            .profiles()
            .iter()
            .filter(|p| intended(p))
            .filter_map(|p| search.profile(p).map(|rank| (rank, p)))
            .collect();
        let mut tabs = Vec::new();
        for tab in self
            .panes
            .ordered_indices(&self.tabs)
            .into_iter()
            .map(|i| &self.tabs[i])
            .filter(|t| !is_utility(t) && !matches!(t.kind, TabKind::NewSession { .. }))
        {
            let title = tab.display_title();
            // A transfer can connect two saved servers. Match either endpoint,
            // including its address/group, even when the tab has been renamed.
            let (profile, side) = match &tab.kind {
                TabKind::FileBrowser { browser } if !query.is_empty() => {
                    let mut hits = browser.panes.iter().enumerate().filter_map(|(i, pane)| {
                        let profile = pane.profile.as_ref().filter(|_| !pane.choose_server)?;
                        search.profile(profile).map(|rank| (rank, profile, i))
                    });
                    match (hits.next(), hits.next()) {
                        (Some((a, _, _)), Some((b, p, i))) if b < a => (Some(p), Some(i)),
                        (Some((a, p, i)), other) => {
                            (Some(p), other.is_none_or(|(b, _, _)| a < b).then_some(i))
                        }
                        _ => (tab.single_storage_profile(), None),
                    }
                }
                TabKind::FileBrowser { .. } => (tab.single_storage_profile(), None),
                _ => (tab.source_profile.as_ref(), None),
            };
            let detail = profile.and_then(profile_subtitle).unwrap_or_else(|| {
                tab.files()
                    .map(|b| b.current().current_path.clone())
                    .unwrap_or_default()
            });
            if explicit.is_some() && !profile.is_some_and(intended) {
                continue;
            }
            let Some(rank) = search.session(profile, &title, &detail) else {
                continue;
            };
            tabs.push(Choice {
                rank,
                section: if tab.is_transfer() {
                    "文件传输"
                } else {
                    "已打开的标签"
                },
                target: Target::Tab(tab.id, side),
                kind: profile.map_or_else(|| tab.protocol(), ConnectionProfile::kind),
                title,
                detail,
            });
        }
        // File bookmarks always resume the exact existing split view.
        // A shell bookmark may intentionally create an additional login.
        profiles.retain(|(_, profile)| {
            !profile.kind().supports_filesystem() || self.library_session(profile).is_none()
        });
        if !query.is_empty() {
            choices.append(&mut tabs);
        }
        let recent = |id: &str| prefs.recent_profiles.iter().position(|p| p == id);
        profiles.sort_by_cached_key(|(_, p)| {
            (
                recent(&p.id).unwrap_or(usize::MAX),
                !prefs.pinned_profiles.contains(&p.id),
                ConnectionName::new(p.display_name()),
            )
        });
        let has_recent = profiles.iter().any(|(_, p)| recent(&p.id).is_some());
        let other = if !query.is_empty() {
            "连接"
        } else if has_recent {
            "其他连接"
        } else {
            "可用连接"
        };
        for (rank, profile) in profiles {
            choices.push(Choice {
                rank,
                section: if query.is_empty() && recent(&profile.id).is_some() {
                    "最近连接"
                } else {
                    other
                },
                target: Target::Profile(profile.id.clone()),
                kind: profile.kind(),
                title: profile.display_name().to_owned(),
                detail: profile
                    .group
                    .clone()
                    .filter(|g| !g.is_empty())
                    .or_else(|| profile_subtitle(profile))
                    .unwrap_or_default(),
            });
        }
        if !self
            .store
            .get("local-default")
            .is_some_and(|p| p.kind() == ProtocolKind::LocalTerminal)
            && let Some(rank) = search.session(
                None,
                "本机终端 本地终端 local shell",
                &shell_name(&LocalTerminalConfig::default()),
            )
        {
            choices.push(Choice {
                rank,
                section: other,
                target: Target::Local,
                kind: ProtocolKind::LocalTerminal,
                title: "本机终端".into(),
                detail: shell_name(&LocalTerminalConfig::default()),
            });
        }
        choices.append(&mut tabs);
        if !query.is_empty() {
            // Stable sorting keeps open tabs ahead of equally good bookmarks
            // and retains recency/pinning only as tie breakers.
            choices.sort_by_key(|c| c.rank);
            for choice in &mut choices {
                choice.section = if choice.rank.metadata_only {
                    "匹配分组或标签"
                } else {
                    "搜索结果"
                };
            }
        }
        if !query.is_empty() && (query.contains("://") || query.contains('@')) && choices.is_empty()
        {
            choices.push(Choice {
                rank: SearchRank::default(),
                section: "快速连接",
                target: Target::Quick,
                kind: query
                    .split_once("://")
                    .and_then(|(scheme, _)| ProtocolKind::from_scheme(scheme))
                    .unwrap_or(ProtocolKind::Ssh),
                title: "连接到输入的地址".into(),
                detail: "回车连接".into(),
            });
        }
        choices
    }

    fn pick_session(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if !self.showing_picker() {
            return;
        }
        let index = self.active_tab.unwrap();
        let picker = self.tabs[index].id;
        let TabKind::NewSession { previous } = self.tabs[index].kind else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        match target {
            Target::Tab(id, side) => {
                let Some(i) = self.tabs.iter().position(|t| t.id == id) else {
                    return;
                };
                self.select_tab(i);
                let tab = &mut self.tabs[i];
                let profile = match &mut tab.kind {
                    TabKind::FileBrowser { browser } => {
                        if let Some(side) = side {
                            browser.active = side;
                        }
                        browser
                            .current()
                            .profile
                            .clone()
                            .or_else(|| tab.single_storage_profile().cloned())
                    }
                    TabKind::LocalTerminal { .. } => tab.source_profile.clone(),
                    _ => None,
                };
                if let Some(profile) = profile {
                    self.remember_profile(&profile);
                }
            }
            Target::Profile(id) => self.open_saved_profile_async(&id, cx),
            Target::Local => {
                self.open_embedded_local_terminal("本机".into(), LocalTerminalConfig::default())
            }
            Target::Quick => {
                let raw = self.ui.picker.query.trim();
                let uri = if raw.contains("://") {
                    raw.to_owned()
                } else {
                    format!("ssh://{raw}")
                };
                match parse_quick_uri(&uri) {
                    Ok(profile) => self.open_profile_async(profile, cx),
                    Err(error) => self.ui.picker.error = Some(error.to_string()),
                }
            }
        }
        if let Some(active) = self.active_tab().map(|t| t.id).filter(|id| *id != picker) {
            if let Some(previous) = previous.filter(|id| *id != active)
                && self
                    .active_tab()
                    .is_some_and(|tab| matches!(tab.kind, TabKind::LocalTerminal { .. }))
            {
                self.ui.return_tabs.insert(active, previous);
            }
            self.close_tab_async(index, cx);
            if let Some(index) = self.tabs.iter().position(|t| t.id == active) {
                self.select_tab(index);
            }
        } else if self.ui.picker.error.is_none() {
            self.ui.picker.error = Some(self.status_message.clone());
        }
        cx.notify();
    }

    pub(super) fn handle_session_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        if self.focused_target == FocusedTarget::TabName {
            if matches!(key, "enter" | "escape") {
                if let Some(tab) = self.active_tab() {
                    self.finish_tab_rename(tab.id, key == "enter", cx);
                }
                return true;
            }
            return self.edit_text_key(event, window, cx);
        }
        if !self.showing_picker() || self.focused_target != FocusedTarget::SessionSearch {
            return false;
        }
        let mods = event.keystroke.modifiers;
        if (mods.platform || mods.control) && key == "f"
            || self.configured_action(event) == Some("search")
        {
            self.focus_session_search(window, cx);
            return true;
        }
        if key == "escape" {
            if self.ui.picker.query.is_empty() {
                self.close_tab_async(self.active_tab.unwrap(), cx);
                self.restore_auth_focus();
            } else {
                self.clear_session_search();
                self.sync_text_editor();
            }
            return true;
        }
        if !matches!(key, "up" | "down" | "enter") || mods.control || mods.platform || mods.alt {
            return false;
        }
        let rows = self.session_choices();
        if rows.is_empty() {
            return true;
        }
        let last = rows.len() - 1;
        let current = self
            .ui
            .picker
            .selected
            .or_else(|| (!self.ui.picker.query.trim().is_empty()).then_some(0));
        if key == "enter" {
            self.pick_session(
                rows[current.unwrap_or(0).min(last)].target.clone(),
                window,
                cx,
            );
        } else {
            let index = if key == "down" {
                current.map_or(0, |n| (n + 1).min(last))
            } else {
                current.map_or(last, |n| n.saturating_sub(1).min(last))
            };
            self.ui.picker.selected = Some(index);
            self.ui.picker.scroll.scroll_to_item(index);
        }
        true
    }
}

impl RiftApp {
    pub(super) fn render_session_picker(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let narrow = width < 540.;
        // The available space excludes the sidebar. The full Ctrl+Shift+K
        // hint can otherwise crowd out the search input on small windows.
        let show_details = width > 400.;
        let choices = self.session_choices();
        let search = div()
            .id("session-search-bar")
            .debug_selector(|| "session-search-bar".into())
            .w_full()
            .flex()
            .items_center()
            .gap(px(9.))
            .px(px(12.))
            .h(px(39.))
            .flex_shrink_0()
            .bg(p.bg_window)
            .rounded(px(9.))
            .border_1()
            .border_color(if self.focused_target == FocusedTarget::SessionSearch {
                p.border_focus
            } else {
                p.border
            })
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _, window, cx| {
                    app.focus_session_search(window, cx);
                }),
            )
            .child(Icon::Search.draw(16., p.text_secondary))
            .child(self.render_row_input_box(
                "session-search",
                FocusedTarget::SessionSearch,
                &self.ui.picker.query,
                if narrow {
                    "搜索主机或标签"
                } else {
                    "搜索主机、连接或已打开的标签"
                },
                p,
                cx,
            ))
            .when(
                show_details && self.ui.picker.query.is_empty() && self.shortcut_enabled("search"),
                |s| {
                    s.child(
                        keycap(self.shortcut_label("search", "k"), p)
                            .debug_selector(|| "session-search-shortcut".into()),
                    )
                },
            )
            .when(!self.ui.picker.query.is_empty(), |s| {
                s.child(
                    icon_button(
                        "session-clear",
                        Icon::Close,
                        "清空搜索",
                        p,
                        cx.listener(|app, _, window, cx| {
                            app.clear_session_search();
                            app.focus_session_search(window, cx);
                        }),
                    )
                    .size(px(22.)),
                )
            });
        let title = choices.first().map_or("搜索结果", |c| c.section);
        let top = div()
            .h(px(38.))
            .px(px(8.))
            .flex()
            .items_center()
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("session-add")
                    .debug_selector(|| "session-add".into())
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .button_motion()
                    .h(px(26.))
                    .px(px(7.))
                    .rounded(px(6.))
                    .text_size(px(12.))
                    .text_color(p.text_secondary)
                    .hover(move |s| s.bg(p.bg_elevated).text_color(p.text_primary))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.open_new_profile_modal(None);
                        cx.notify();
                    }))
                    .child(Icon::Plus.draw(14., p.text_secondary))
                    .child("新建连接"),
            );
        let mut list = div()
            .id("session-results")
            .debug_selector(|| "session-results".into())
            .flex()
            .flex_col()
            .w_full()
            .min_h(px(0.))
            .overflow_y_scroll()
            .track_scroll(&self.ui.picker.scroll);
        if choices.is_empty() {
            list = list.child(
                div()
                    .debug_selector(|| "session-empty".into())
                    .p(px(20.))
                    .text_center()
                    .text_color(p.text_muted)
                    .child("没有匹配的连接或标签"),
            );
        }
        let selected = self
            .ui
            .picker
            .selected
            .or_else(|| (!self.ui.picker.query.trim().is_empty()).then_some(0));
        let mut last = title;
        for (index, choice) in choices.into_iter().enumerate() {
            let active = selected == Some(index);
            let target = choice.target.clone();
            let selector = choice.id();
            let address = match &choice.target {
                Target::Profile(id) if !narrow => self
                    .store
                    .get(id)
                    .filter(|p| p.kind() == ProtocolKind::Ssh)
                    .and_then(profile_subtitle)
                    .filter(|addr| addr != &choice.detail && !choice.title.contains(addr)),
                _ => None,
            };
            let (bg, fg) = p.protocol_badge(choice.kind);
            let live = matches!(choice.target, Target::Tab(..));
            let glyph = match choice.target {
                Target::Quick => Icon::Flash,
                Target::Tab(id, _)
                    if self.tabs.iter().any(|t| {
                        t.id == id
                            && matches!(t.kind, TabKind::FileBrowser { .. })
                            && t.single_storage_profile().is_none()
                    }) =>
                {
                    Icon::Folder
                }
                Target::Tab(id, _) => self
                    .tabs
                    .iter()
                    .find(|tab| tab.id == id)
                    .map_or_else(|| Icon::protocol(choice.kind), |tab| self.tab_glyph(tab)),
                Target::Profile(ref id) => self.store.get(id).map_or_else(
                    || Icon::protocol(choice.kind),
                    |profile| self.profile_glyph(profile),
                ),
                Target::Local => self.local_glyph(),
            };
            let mut group = div().flex_shrink_0().w_full().flex().flex_col();
            if choice.section != last {
                last = choice.section;
                group = group.child(
                    div()
                        .h(px(37.))
                        .flex()
                        .px(px(10.))
                        .items_center()
                        .text_size(px(12.))
                        .text_color(p.text_secondary)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(last),
                );
            }
            let profile_id = match &choice.target {
                Target::Profile(id) => Some(id.clone()),
                _ => None,
            };
            let row = div()
                .id(SharedString::from(selector.clone()))
                .debug_selector(move || selector)
                .w_full()
                .h(px(43.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(10.))
                .rounded(px(7.))
                .button_motion()
                .when(index % 2 == 1, |s| s.bg(p.bg_surface_alt.opacity(0.82)))
                .when(active, |s| s.bg(p.accent_soft))
                .when(!active, |s| s.hover(move |s| s.bg(p.bg_elevated)))
                .when_some(profile_id, |s, id| {
                    s.on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |app, event: &MouseDownEvent, _, cx| {
                            app.open_menu(Menu::Profile(id.clone()), event.position);
                            cx.notify();
                            cx.stop_propagation();
                        }),
                    )
                })
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.pick_session(target.clone(), window, cx)
                }))
                .child(
                    div()
                        .size(px(23.))
                        .flex_shrink_0()
                        .rounded(px(7.))
                        .bg(bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(glyph.draw(15., fg)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .min_w(px(0.))
                                .truncate()
                                .text_ellipsis_middle()
                                .font_weight(FontWeight::MEDIUM)
                                .child(choice.title),
                        )
                        .when_some(address, |s, address| {
                            s.child(
                                div()
                                    .min_w(px(0.))
                                    .text_size(px(12.))
                                    .text_color(p.text_muted)
                                    .truncate()
                                    .text_ellipsis_middle()
                                    .child(address),
                            )
                        }),
                )
                .when(live && !self.ui.picker.query.trim().is_empty(), |s| {
                    s.child(
                        dot(p.success)
                            .id("live")
                            .tooltip(hint("切换到已打开的标签", p)),
                    )
                })
                .when(!choice.detail.is_empty() && show_details, |s| {
                    s.child(
                        div()
                            .min_w(px(0.))
                            .max_w(gpui::relative(0.45))
                            .truncate()
                            .text_ellipsis_middle()
                            .text_size(px(12.))
                            .text_color(p.text_muted)
                            .child(choice.detail),
                    )
                })
                .when(active, |s| s.child(Icon::Return.draw(15., p.accent)))
                .when(live && !active, |s| {
                    s.child(Icon::Chevron.draw(14., p.text_muted))
                });
            list = list.child(group.child(row));
        }
        div()
            .id("session-picker")
            .debug_selector(|| "session-picker".into())
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .px(px(if narrow { 12. } else { 28. }))
            .when(width < 720. + 2. * glass::TOOL_CLEARANCE, |s| {
                s.pr(px(glass::TOOL_CLEARANCE))
            })
            .pt(px(if narrow { 18. } else { 42. }))
            .pb(px(22.))
            .child(
                div()
                    .w_full()
                    .max_w(px(720.))
                    .min_h(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(search)
                    .when_some(self.ui.picker.error.clone(), |s, err| {
                        s.child(
                            div()
                                .text_size(px(12.))
                                .debug_selector(|| "session-error".into())
                                .text_color(p.danger)
                                .child(err),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_h(px(0.))
                            .rounded(px(12.))
                            .p(px(7.))
                            .bg(self.pane_tint(p.bg_surface))
                            .child(top)
                            .child(list),
                    ),
            )
            .into_any_element()
    }
}

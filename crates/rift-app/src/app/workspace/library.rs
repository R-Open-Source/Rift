//! The connection library occupies the workspace when no tab is being viewed.
//! It neither owns a session nor alters the user's sidebar preference.
use super::*;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Section {
    #[default]
    Connections,
    Credentials,
    #[cfg(feature = "online")]
    Reign,
}

#[derive(Default)]
pub(super) struct Library {
    scroll: ScrollHandle,
    cursor: Option<String>,
    section: Section,
}

#[derive(Clone, Copy)]
struct Layout {
    left: f32,
    right: f32,
    width: f32,
    columns: usize,
    list: bool,
}

impl Layout {
    fn new(width: f32, list: bool) -> Self {
        let left = if width < 540. { 14. } else { 26. };
        // Leave the trailing card menu accessible as rows scroll behind the stack.
        let right = glass::TOOL_CLEARANCE;
        let width = (width - left - right).max(1.);
        let columns = if list {
            1
        } else {
            (((width + 12.) / 292.).floor() as usize).max(1)
        };
        Self {
            left,
            right,
            width,
            columns,
            list,
        }
    }
}

pub(super) fn element(name: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let name = name.into();
    div()
        .id(name.clone())
        .debug_selector(move || name.to_string())
}

/// Copy a quick-connect address, never the display label or authentication data.
pub(super) fn connection_address(profile: &ConnectionProfile) -> String {
    match &profile.config {
        ConnectionConfig::LocalTerminal(config) => {
            let dir = config
                .working_dir
                .as_deref()
                .and_then(|d| d.to_str())
                .unwrap_or_default();
            format!("local://{dir}")
        }
        ConnectionConfig::S3(config) => {
            let prefix = config.prefix.trim_start_matches('/');
            let mut uri = format!("s3://{}", config.bucket);
            if !prefix.is_empty() {
                uri.push('/');
                uri.push_str(prefix);
            }
            uri.push_str("?region=");
            uri.push_str(&config.region);
            if let Some(endpoint) = &config.endpoint {
                uri.push_str("&endpoint=");
                uri.push_str(endpoint);
            }
            if config.force_path_style {
                uri.push_str("&path_style=true");
            }
            uri
        }
        _ => profile.endpoint_summary(),
    }
}

impl RiftApp {
    pub(in crate::app) fn showing_credentials(&self) -> bool {
        self.active_tab.is_none() && self.ui.library.section == Section::Credentials
    }

    pub(in crate::app) fn showing_reign(&self) -> bool {
        #[cfg(feature = "online")]
        {
            self.active_tab.is_none() && self.ui.library.section == Section::Reign
        }
        #[cfg(not(feature = "online"))]
        {
            false
        }
    }

    pub(in crate::app) fn enter_library(&mut self, credentials: bool) {
        self.hide_credential();
        if let Some(tab) = self.active_tab().filter(|t| !is_utility(t)) {
            self.ui.last_session = Some(tab.id);
        }
        self.active_tab = None;
        self.ui.library.section = if credentials {
            Section::Credentials
        } else {
            Section::Connections
        };
        self.ui.previous_focus = None;
        self.restore_workspace_focus();
        self.cancel_terminal_gesture();
        self.terminal_view_state.borrow_mut().clear_selection();
        self.status_message.clear();
        self.sync_text_editor();
        self.text_editor.select_all();
    }

    pub(in crate::app) fn show_library(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_library(false);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn return_to_session(&mut self) {
        if let Some(i) = self
            .tabs
            .iter()
            .position(|t| Some(t.id) == self.ui.last_session)
            .or_else(|| self.tabs.iter().rposition(|t| !is_utility(t)))
        {
            self.select_tab(i);
        }
    }

    pub(in crate::app) fn reset_library_cursor(&mut self) {
        self.ui.library.cursor = None;
        self.ui.library.scroll.set_offset(Default::default());
    }

    pub(super) fn toggle_pin(&mut self, id: &str) {
        let pins = &mut self.settings.settings_mut().pinned_profiles;
        if !pins.remove(id) {
            pins.insert(id.to_string());
        }
        self.persist_settings();
        self.reset_library_cursor();
    }

    /// The session must still represent this exact configuration. A profile
    /// may have changed its destination since an older tab was created.
    pub(super) fn library_session(&self, profile: &ConnectionProfile) -> Option<usize> {
        if profile.kind().supports_filesystem() {
            return self.storage_position(profile).map(|(index, _)| index);
        }
        self.tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                matches!(&t.kind, TabKind::LocalTerminal {session, ..} if session.is_alive())
                    && t.source_profile
                        .as_ref()
                        .is_some_and(|p| p.id == profile.id && p.config == profile.config)
            })
            .max_by_key(|(index, t)| (Some(t.id) == self.ui.last_session, *index))
            .map(|(i, _)| i)
    }

    fn library_status(
        &self,
        profile: &ConnectionProfile,
        p: ThemePalette,
    ) -> Option<(&'static str, gpui::Rgba)> {
        let tab = &self.tabs[self.library_session(profile)?];
        if let Some((_, side)) = self.storage_position(profile)
            && let Some(pane) = tab.files().map(|b| &b.panes[side])
            && !pane.choose_server
            && pane
                .profile
                .as_ref()
                .is_some_and(|p| p.id == profile.id && p.config == profile.config)
        {
            return Some(("已连接", p.success));
        }
        Some(if self.file_ui.awaiting_auth(tab.id) {
            ("待认证", p.warning)
        } else {
            match &tab.kind {
                TabKind::RemoteProfile {
                    last_error: Some(_),
                    ..
                } if tab.loading.is_none() => ("连接失败", p.danger),
                TabKind::RemoteProfile { .. } if tab.loading.is_none() => ("未连接", p.text_muted),
                TabKind::RemoteProfile { .. } => ("连接中", p.warning),
                TabKind::LocalTerminal { ssh: Some(_), .. } if tab.ssh_session().is_none() => {
                    ("连接中", p.warning)
                }
                TabKind::LocalTerminal { ssh: None, .. } => ("已打开", p.success),
                _ => ("已连接", p.success),
            }
        })
    }

    fn activate_connection(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        let Some(profile) = self.store.get(id).cloned() else {
            return;
        };
        if !profile.kind().supports_filesystem()
            && let Some(index) = self.library_session(&profile)
        {
            self.select_tab(index);
            self.remember_profile(&profile);
        } else {
            // The existing storage path also restores pending authentication,
            // retry state, the current directory and the split position.
            self.open_profile_async(profile, cx);
        }
        cx.notify();
    }

    /// The grid, list and keyboard navigation share one order. A search
    /// match outranks a pinned item when the pin is a less relevant hit.
    fn library_profiles(&self) -> Vec<&ConnectionProfile> {
        let pins = &self.settings.settings().pinned_profiles;
        let search = rift_core::ConnectionSearch::new(&self.search_query);
        let protocol = self.filter.as_option();
        let mut profiles: Vec<_> = self
            .store
            .profiles()
            .iter()
            .filter(|p| protocol.is_none_or(|kind| p.kind() == kind) && self.ui.groups.matches(p))
            .filter_map(|p| search.profile(p).map(|rank| (rank, p)))
            .collect();
        profiles.sort_by_cached_key(|(rank, p)| {
            (
                *rank,
                !pins.contains(&p.id),
                ConnectionName::new(p.display_name()),
            )
        });
        profiles.into_iter().map(|(_, p)| p).collect()
    }

    pub(super) fn handle_library_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        #[cfg(feature = "online")]
        if self.showing_reign() {
            return self.reign_key(event, window, cx);
        }
        if key == "f" && (mods.platform || mods.control) && !mods.alt {
            self.focused_target = FocusedTarget::ConnectionSearch;
            window.focus(&self.focus_handle, cx);
            self.sync_text_editor();
            self.text_editor.select_all();
            return true;
        }
        if self.showing_credentials() {
            if key == "escape" {
                if self.cancel_credential_action() {
                    return true;
                }
                if self.management.credential_query.is_empty() {
                    self.show_library(window, cx);
                } else {
                    self.management.credential_query.clear();
                    self.sync_text_editor();
                }
                return true;
            }
            // A search in credentials must never open a hidden connection.
            return matches!(key, "up" | "down" | "enter");
        }
        if self.focused_target != FocusedTarget::ConnectionSearch {
            return false;
        }
        if key == "escape" {
            if !self.search_query.is_empty() {
                self.set_search_query("");
                self.sync_text_editor();
            } else if self.filter != ProtocolFilter::All {
                self.set_filter(ProtocolFilter::All);
            } else if self.ui.groups.filtered() {
                self.clear_group_filter();
            } else {
                self.return_to_session();
            }
            return true;
        }
        if !matches!(key, "up" | "down" | "enter")
            || mods.platform
            || mods.control
            || mods.shift
            || mods.alt
        {
            return false;
        }
        let width = f32::from(window.viewport_size().width);
        let layout = Layout::new(
            width - sidebar_size(width, self.sidebar_collapsed()) - self.catalog_rail_width(width),
            self.settings.settings().connection_list_view,
        );
        let results: Vec<_> = self
            .library_profiles()
            .into_iter()
            .enumerate()
            .map(|(i, p)| (i / layout.columns, p.id.as_str()))
            .collect();
        if results.is_empty() {
            return true;
        }
        let selected = results
            .iter()
            .position(|(_, id)| Some(*id) == self.ui.library.cursor.as_deref())
            .or_else(|| (!self.search_query.trim().is_empty()).then_some(0));
        if key == "enter" {
            if selected.is_some() || !self.search_query.trim().is_empty() || results.len() == 1 {
                let id = results[selected.unwrap_or(0)].1.to_owned();
                self.activate_connection(&id, window, cx);
            }
        } else {
            let end = results.len() - 1;
            let index = if key == "down" {
                selected.map_or(0, |i| (i + 1).min(end))
            } else {
                selected.map_or(end, |i| i.saturating_sub(1))
            };
            let (row, id) = results[index];
            self.ui.library.scroll.scroll_to_item(row);
            self.ui.library.cursor = Some(id.into());
        }
        true
    }

    // The catalog owns its secondary navigation. It never changes the user's
    // session layout or reserves any space when a terminal or files are active.
    fn catalog_rail_width(&self, width: f32) -> f32 {
        if self.sidebar_collapsed() && width >= 850. {
            184.
        } else {
            0.
        }
    }

    pub(super) fn render_connection_center(
        &self,
        available: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let rail = self.catalog_rail_width(available);
        let width = available - rail;
        let pad = if width < 540. { 14. } else { 26. };
        let stacked = rail == 0. && width - 2. * pad < 400.;
        let auxiliary = self.showing_reign();
        let content = match self.ui.library.section {
            #[cfg(feature = "online")]
            Section::Reign => self.render_reign(width, p, cx),
            Section::Credentials => self.render_keychain(width, p, cx),
            _ => self.render_library(width, p, cx),
        };
        element("connection-center")
            .flex()
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .when(rail > 0., |s| {
                s.child(
                    element("library-sidebar")
                        .w(px(rail))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .pl(px(14.))
                        .pt(px(10.))
                        .pb(px(12.))
                        .gap(px(18.))
                        .child(self.library_sections(rail - 14., true, p, cx)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .when(stacked && !auxiliary, |s| {
                        s.child(
                            div()
                                .mt(px(9.))
                                .pl(px(pad))
                                .flex_shrink_0()
                                .child(self.library_sections(width - 2. * pad, false, p, cx)),
                        )
                    })
                    .when(!auxiliary || rail == 0., |s| {
                        s.child(
                            div()
                                .mt(px(10.))
                                .pl(px(pad))
                                .flex_shrink_0()
                                .child(if auxiliary {
                                    self.library_sections(
                                        (width - 2. * pad).min(if cfg!(feature = "online") {
                                            368.
                                        } else {
                                            264.
                                        }),
                                        false,
                                        p,
                                        cx,
                                    )
                                    .into_any_element()
                                } else {
                                    self.library_toolbar(
                                        width - pad * 2.,
                                        rail > 0. || stacked,
                                        p,
                                        cx,
                                    )
                                    .into_any_element()
                                }),
                        )
                    })
                    .child(content),
            )
            .into_any_element()
    }

    fn library_sections(
        &self,
        width: f32,
        vertical: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let labels = vertical || width >= if cfg!(feature = "online") { 335. } else { 235. };
        let mut tabs = element("library-sections")
            .w(px(width))
            .relative()
            .flex()
            .flex_shrink_0()
            .gap(px(3.))
            .rounded(px(8.))
            .when(vertical, |s| s.flex_col())
            .when(!vertical, |s| {
                s.h(px(31.))
                    .items_center()
                    .p(px(2.))
                    .bg(p.bg_window.opacity(0.50))
            })
            .map(|s| {
                s.child(self.ui.motion.section.underlay(
                    if vertical {
                        p.accent_soft
                    } else {
                        p.bg_elevated
                    },
                    6.,
                    self.motion_enabled(cx),
                ))
            });
        for (section, id, name, icon) in [
            (
                Section::Connections,
                "library-connections",
                "连接",
                Icon::Server,
            ),
            (
                Section::Credentials,
                "library-credentials",
                "登录凭据",
                Icon::Key,
            ),
            #[cfg(feature = "online")]
            (Section::Reign, "library-reign", "账号与同步", Icon::Cloud),
        ] {
            let selected = self.ui.library.section == section;
            #[cfg(feature = "online")]
            let needs_attention = section == Section::Reign && self.reign.attention();
            #[cfg(not(feature = "online"))]
            let needs_attention = false;
            let color = if selected { p.accent } else { p.text_secondary };
            tabs = tabs.child(
                element(id)
                    .relative()
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .when(vertical, |s| s.w_full().h(px(33.)).px(px(10.)).gap(px(9.)))
                    .when(!vertical, |s| {
                        s.justify_center()
                            .h_full()
                            .gap(px(5.))
                            .when(labels && section != Section::Connections, |s| {
                                s.flex_shrink_0().w(px(90.))
                            })
                            .when(!labels || section == Section::Connections, |s| s.flex_1())
                    })
                    .text_size(px(12.))
                    .text_color(color)
                    .button_motion()
                    .tooltip(hint(name, p))
                    .when(selected, |s| {
                        s.child(self.ui.motion.section.marker(section as u64))
                    })
                    .when(!selected, |s| s.hover(move |s| s.bg(p.bg_surface_alt)))
                    .child(icon.draw(15., if needs_attention { p.warning } else { color }))
                    .when(labels, |s| s.child(name))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        match section {
                            Section::Connections => app.show_library(window, cx),
                            Section::Credentials if !app.showing_credentials() => {
                                app.open_keychain(cx)
                            }
                            #[cfg(feature = "online")]
                            Section::Reign if !app.showing_reign() => {
                                app.enter_library(false);
                                app.ui.library.section = Section::Reign;
                                app.focus_reign(cx);
                                app.sync_text_editor();
                                cx.notify();
                            }
                            _ => {}
                        }
                        window.focus(&app.focus_handle, cx);
                    })),
            );
        }
        tabs
    }

    fn library_toolbar(
        &self,
        width: f32,
        rail: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let focused = self.focused_target == FocusedTarget::ConnectionSearch;
        let credentials = self.showing_credentials();
        let query = if credentials {
            &self.management.credential_query
        } else {
            &self.search_query
        };
        let sections = if rail {
            0.
        } else if cfg!(feature = "online") {
            if width >= 755. { 360. } else { 120. }
        } else if width >= 755. {
            254.
        } else {
            93.
        };
        let total = width;
        let width = total - sections - 8.;
        let narrow = width < 510.;
        let compact = width < 365.;
        let tiny = width < 252.;
        let fold_layout = total < 202.;
        let height = px(31.);
        let search = element("library-search-box")
            .h(height)
            .flex()
            .items_center()
            .gap(px(if compact { 5. } else { 8. }))
            .flex_1()
            .min_w(px(0.))
            .pl(px(if compact { 7. } else { 10. }))
            .pr(px(3.))
            .bg(p.bg_window.opacity(0.55))
            .rounded(px(8.))
            .border_1()
            .border_color(if focused && !query.is_empty() {
                p.border_focus
            } else {
                p.border
            })
            .child(Icon::Search.draw(16., p.text_muted))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _, window, cx| {
                    app.focused_target = FocusedTarget::ConnectionSearch;
                    window.focus(&app.focus_handle, cx);
                    app.sync_text_editor();
                    cx.notify();
                }),
            )
            .child(self.render_row_input_box(
                if credentials {
                    "credential-search"
                } else {
                    "connection-search"
                },
                FocusedTarget::ConnectionSearch,
                query,
                if compact {
                    "搜索"
                } else if credentials {
                    "搜索凭据、用户名或密钥"
                } else if narrow {
                    "搜索连接"
                } else {
                    "搜索名称、地址、分组或标签"
                },
                p,
                cx,
            ))
            .when(!query.is_empty(), |s| {
                s.child(
                    icon_button(
                        "clear-search",
                        Icon::Close,
                        "清空搜索",
                        p,
                        cx.listener(|app, _, window, cx| {
                            if app.showing_credentials() {
                                app.management.credential_query.clear();
                                app.focused_target = FocusedTarget::ConnectionSearch;
                                app.sync_text_editor();
                                window.focus(&app.focus_handle, cx);
                                cx.notify();
                            } else {
                                app.set_search_query("");
                                app.show_library(window, cx);
                            }
                        }),
                    )
                    .size(px(25.)),
                )
            });
        let toolbar = div()
            .debug_selector(|| "library-toolbar".into())
            .w(px(total))
            .h(height)
            .flex()
            .items_center()
            .flex_shrink_0()
            .gap(px(if tiny {
                3.
            } else if compact {
                5.
            } else {
                8.
            }))
            .when(!rail, |s| {
                s.child(self.library_sections(sections, false, p, cx))
            })
            .child(search);
        if credentials {
            return toolbar
                .child(icon_button(
                    "credential-refresh",
                    Icon::Restart,
                    "刷新密钥",
                    p,
                    cx.listener(|app, _, _, cx| {
                        app.hide_credential();
                        app.management.credential_error = None;
                        app.refresh_local_keys(cx);
                        cx.notify();
                    }),
                ))
                .child(
                    element("credential-new")
                        .h(height)
                        .px(px(if compact { 7. } else { 12. }))
                        .rounded(px(8.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .flex_shrink_0()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .bg(p.accent)
                        .text_color(p.text_on_accent)
                        .button_motion()
                        .hover(move |s| s.bg(p.accent.blend(p.text_primary.opacity(0.13))))
                        .tooltip(hint("新建凭据", p))
                        .child(Icon::Plus.draw(16., p.text_on_accent))
                        .when(!compact, |s| s.child("新建凭据"))
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.new_identity(ProtocolKind::Ssh);
                            cx.notify();
                        })),
                );
        }
        let filter = self.filter.as_option();
        let filtering = filter.is_some();
        let filter_btn = element("filter-menu")
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(px(7.))
            .h(height)
            .px(px(if narrow { 6. } else { 9. }))
            .when(filtering, |s| s.bg(p.accent_soft))
            .rounded(px(8.))
            .text_size(px(12.))
            .text_color(p.text_secondary)
            .button_motion()
            .hover(move |s| s.bg(p.bg_elevated))
            .child(Icon::Filter.draw(
                15.,
                if filtering {
                    p.accent
                } else {
                    p.text_secondary
                },
            ))
            .when(!narrow || (!compact && filter.is_some()), |s| {
                s.child(filter.map_or("全部协议", ProtocolKind::short_label))
            })
            .when(!narrow, |s| s.child(Icon::Down.draw(13., p.text_muted)))
            .tooltip(hint(
                filter.map_or_else(
                    || "按协议筛选".to_owned(),
                    |k| format!("筛选 · {}", k.short_label()),
                ),
                p,
            ))
            .on_click(cx.listener(move |app, e: &ClickEvent, _, cx| {
                app.open_menu(
                    Menu::Protocol {
                        include_groups: tiny && !app.has_group_cards(),
                        include_layout: fold_layout,
                    },
                    e.position() + point(px(18.), px(16.)),
                );
                cx.notify();
            }));
        let mut modes = div()
            .flex()
            .items_center()
            .flex_shrink_0()
            .p(px(2.))
            .gap(px(2.))
            .bg(p.bg_window.opacity(0.43))
            .rounded(px(7.))
            .relative()
            .child(
                self.ui
                    .motion
                    .layout
                    .underlay(p.bg_elevated, 5., self.motion_enabled(cx)),
            );
        for (list, id, icon, label) in [
            (false, "library-grid", Icon::Grid, "卡片视图"),
            (true, "library-list", Icon::List, "列表视图"),
        ] {
            let active = self.settings.settings().connection_list_view == list;
            if width < 212. && active {
                continue;
            }
            modes = modes.child(
                element(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .h(px(27.))
                    .w(px(if compact { 25. } else { 31. }))
                    .button_motion()
                    .tooltip(hint(label, p))
                    .relative()
                    .when(active, |s| {
                        s.child(self.ui.motion.layout.marker(u64::from(list)))
                    })
                    .when(!active, |s| s.hover(move |s| s.bg(p.bg_surface_alt)))
                    .child(icon.draw(16., if active { p.accent } else { p.text_muted }))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.settings.settings_mut().connection_list_view = list;
                        app.reset_library_cursor();
                        app.persist_settings();
                        cx.notify();
                    })),
            );
        }
        let create = element("btn-new-profile")
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .h(height)
            .w(px(if compact {
                31.
            } else if narrow {
                92.
            } else {
                100.
            }))
            .rounded(px(8.))
            .button_motion()
            .bg(p.accent)
            .text_color(p.text_on_accent)
            .hover(move |s| s.bg(p.accent.blend(p.text_primary.opacity(0.13))))
            .font_weight(FontWeight::SEMIBOLD)
            .child(Icon::Plus.draw(if compact { 18. } else { 16. }, p.text_on_accent))
            .when(!compact, |s| s.child("新建连接"))
            .tooltip(hint(self.shortcut_hint("new-connection", "新建连接"), p))
            .on_click(cx.listener(|app, _, window, cx| {
                app.open_new_profile_modal(None);
                window.focus(&app.focus_handle, cx);
                cx.notify();
            }));
        toolbar
            .when(!self.has_group_cards() && !tiny, |s| {
                s.child(self.groups_button(width, p, cx))
            })
            .child(filter_btn)
            .when(!fold_layout, |s| s.child(modes))
            .child(create)
    }

    fn library_connection(
        &self,
        profile: &ConnectionProfile,
        layout: Layout,
        first: bool,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = profile.id.clone();
        let open_id = id.clone();
        let context_id = id.clone();
        let kind = profile.kind();
        let name = profile.display_name().to_owned();
        let (badge, fg) = p.protocol_badge(kind);
        let label = match &profile.config {
            ConnectionConfig::LocalTerminal(config) => {
                let shell = shell_name(config);
                if name.eq_ignore_ascii_case(&shell) {
                    kind.short_label().to_owned()
                } else {
                    shell
                }
            }
            _ => kind.short_label().to_owned(),
        };
        let status = self.library_status(profile, p);
        let address = match &profile.config {
            ConnectionConfig::S3(_) => String::new(),
            ConnectionConfig::LocalTerminal(config) => config
                .working_dir
                .as_ref()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default(),
            _ => profile_subtitle(profile).unwrap_or_else(|| profile.endpoint_summary()),
        };
        let focused = self.ui.library.cursor.as_ref().map_or_else(
            || first && !self.search_query.trim().is_empty(),
            |cursor| cursor == &id,
        );
        let list = layout.list;
        let trimmed = name.trim();
        let detail = (!address.is_empty()
            && !trimmed.contains(&address)
            && !trimmed.eq_ignore_ascii_case(&address)
            && !trimmed.eq_ignore_ascii_case(&profile.endpoint_summary()))
        .then_some(address);
        let hover = self
            .ssh_route_hint(profile)
            .or_else(|| if list { None } else { detail.clone() });
        let specs = if list {
            self.host_details(profile, layout.width, p)
        } else {
            None
        };
        let tint = if focused {
            p.accent_soft
        } else if list {
            p.bg_window
        } else {
            p.bg_surface
        };
        let primary = element(format!("library-name-{}", profile.id))
            .flex()
            .items_center()
            .min_w(px(0.))
            .gap(px(8.))
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(if list { 12. } else { 14. }))
                    .text_color(p.text_primary)
                    .child(name),
            )
            .when_some(status, |s, (_, color)| s.child(dot(color)))
            .when(
                self.settings
                    .settings()
                    .pinned_profiles
                    .contains(&profile.id),
                |s| {
                    let pin_id = format!("library-pin-{}", profile.id);
                    s.child(
                        Icon::Pin
                            .draw(13., p.accent)
                            .debug_selector(move || pin_id.clone()),
                    )
                },
            );
        let badge_size = if list { 26. } else { 36. };
        let glyph = self.profile_glyph(profile);
        let mark = div()
            .size(px(badge_size))
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .rounded(px(9.))
            .bg(badge)
            .child(glyph.draw(if list { 16. } else { 20. }, fg));
        let options = icon_button(
            format!("profile-more-{id}"),
            Icon::More,
            "连接操作",
            p,
            cx.listener(move |app, e: &ClickEvent, _, cx| {
                cx.stop_propagation();
                app.open_menu(Menu::Profile(id.clone()), e.position());
                cx.notify();
            }),
        )
        .size(px(26.));
        let caption = element(format!("library-caption-{}", profile.id))
            .flex()
            .items_center()
            .gap(px(7.))
            .text_size(px(11.))
            .line_height(px(16.))
            .text_color(p.text_muted)
            .min_w(px(0.))
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(px(96.))
                    .truncate()
                    .text_color(if list { fg } else { p.text_muted })
                    .child(label),
            )
            .when_some(detail.filter(|_| list), |s, text| {
                s.child(
                    element(format!("library-address-{}", profile.id))
                        .min_w(px(0.))
                        .truncate()
                        .child(text),
                )
            })
            .when_some(
                status.filter(|(_, color)| !list || *color != p.success),
                |s, (label, color)| s.child(div().flex_shrink_0().text_color(color).child(label)),
            );
        let mut entry =
            element(format!("open-{open_id}"))
                .min_w(px(0.))
                .flex_1()
                .flex()
                .justify_center()
                .button_motion()
                .when_some(hover, |s, text| s.tooltip(hint(text, p)))
                .bg(tint)
                .rounded(px(if list { 7. } else { 10. }))
                .border_1()
                .border_color(if focused {
                    p.border_focus
                } else if list {
                    p.border.opacity(0.)
                } else {
                    p.border
                })
                .hover(move |s| {
                    s.bg(if focused {
                        p.accent_soft
                    } else {
                        p.bg_surface_alt
                    })
                    .border_color(if focused {
                        p.accent
                    } else {
                        p.text_muted.opacity(0.38)
                    })
                })
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |app, e: &MouseDownEvent, _, cx| {
                        app.open_menu(Menu::Profile(context_id.clone()), e.position);
                        cx.notify();
                    }),
                )
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.activate_connection(&open_id, window, cx)
                }));
        entry = entry
            .h(px(if list { 42. } else { 68. }))
            .items_center()
            .gap(px(if list { 10. } else { 11. }))
            .px(px(if list { 10. } else { 14. }))
            .child(mark);
        entry = entry
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .when(list, |s| s.items_center().gap(px(10.)))
                    .when(!list, |s| s.flex_col().gap(px(1.)))
                    .child(primary)
                    .child(caption),
            )
            .when_some(specs, |s, specs| s.child(specs))
            .child(options);
        entry.into_any_element()
    }

    pub(super) fn render_library(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let layout = Layout::new(width, self.settings.settings().connection_list_view);
        let profiles = self.library_profiles();
        let total = profiles.len();
        let all = self.store.profiles().len();
        let mut body = element("connection-library")
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .pl(px(layout.left))
            .pr(px(layout.right));

        // Keep actionable failures visible without reserving a footer on every page.
        let message = self.status_message.as_str();
        if !matches!(message, "" | "就绪")
            && (!message.starts_with("已") || message.contains("失败"))
        {
            body = body.child(
                element("library-notice")
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .mt(px(10.))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(7.))
                    .bg(p.danger_soft)
                    .text_color(p.danger)
                    .text_size(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .child(message.to_owned()),
                    )
                    .tooltip(hint(message.to_owned(), p))
                    .child(
                        icon_button(
                            "dismiss-library-notice",
                            Icon::Close,
                            "关闭提示",
                            p,
                            cx.listener(|app, _, _, cx| {
                                app.status_message.clear();
                                cx.notify();
                            }),
                        )
                        .size(px(20.)),
                    ),
            );
        }
        if self.has_group_cards() {
            body = body.child(self.library_group_cards(layout.width, total, p, cx));
        }
        let shift = self.ui.motion.frame.results;
        let mut list = element("library-results")
            .relative()
            .top(px((-9. * shift).round()))
            .opacity(1. - shift.abs() * 0.46)
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .track_scroll(&self.ui.library.scroll)
            .overflow_y_scroll()
            .mt(px(10.))
            .pb(px(14.))
            .gap(px(if layout.list { 3. } else { 11. }));
        for (row, entries) in profiles.chunks(layout.columns).enumerate() {
            let mut line = div()
                .w_full()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(12.));
            for (i, profile) in entries.iter().enumerate() {
                line =
                    line.child(self.library_connection(profile, layout, row == 0 && i == 0, p, cx));
            }
            for _ in entries.len()..layout.columns {
                line = line.child(div().flex_1().min_w(px(0.)).px(px(15.)));
            }
            list = list.child(line);
        }
        if total == 0 {
            let empty_group = self.ui.groups.selected_name().is_some()
                && self.search_query.is_empty()
                && self.filter == ProtocolFilter::All;
            list = list.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .child(Icon::Library.draw(30., p.text_muted))
                    .child(div().text_size(px(14.)).text_color(p.text_secondary).child(
                        if empty_group {
                            "此分组暂无连接"
                        } else if all == 0 {
                            "还没有保存的连接"
                        } else {
                            "没有匹配的连接"
                        },
                    ))
                    .child(
                        element("library-empty-action")
                            .px(px(9.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .button_motion()
                            .text_color(p.accent)
                            .hover(move |s| s.bg(p.bg_surface))
                            .child(if empty_group {
                                "在此分组新建连接"
                            } else if all == 0 {
                                "添加第一个连接"
                            } else {
                                "清除筛选"
                            })
                            .on_click(cx.listener(move |app, _, window, cx| {
                                if all == 0 || empty_group {
                                    app.open_new_profile_modal(None);
                                } else {
                                    app.clear_group_filter();
                                    app.set_filter(ProtocolFilter::All);
                                    app.set_search_query("");
                                    app.show_library(window, cx);
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        body.child(list).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn connection_center_never_offers_terminal_pairing(cx: &mut gpui::TestAppContext) {
        let (app, cx) = cx.add_window_view(|_, cx| {
            let mut app = RiftApp::new(ProfileStore::with_starter_profiles(), cx);
            // Keep the legacy preferences intact on upgrades. They no longer
            // start a network connection or enable any sharing surfaces.
            app.settings.settings_mut().device_paired = true;
            app.settings.settings_mut().sync_connections = true;
            app
        });
        for width in [1260., 810., 500.] {
            cx.simulate_resize(gpui::size(px(width), px(620.)));
            cx.run_until_parked();
            assert!(cx.debug_bounds("library-connections").is_some());
            assert!(cx.debug_bounds("library-credentials").is_some());
            assert_eq!(
                cx.debug_bounds("library-reign").is_some(),
                cfg!(feature = "online")
            );
            for id in [
                "library-devices",
                "devices-page",
                "device-pair",
                "pair-code",
                "terminal-sharing",
            ] {
                assert!(cx.debug_bounds(id).is_none());
            }
            assert!(app.read_with(cx, |a, _| a.settings.settings().device_paired
                && a.settings.settings().sync_connections));
        }
    }

    #[gpui::test]
    fn profiles_sort_logins_and_hosts_naturally_without_losing_search_or_pins(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut store = ProfileStore::new_in_memory();
        for (id, name) in [
            ("three", "ifly3@192.0.2.103"),
            ("ten", "ifly10@192.0.2.103"),
            ("base", "ifly@192.0.2.103"),
            ("first", "ifly@192.0.2.9"),
        ] {
            let mut profile = parse_quick_uri(&format!("ssh://{name}")).unwrap();
            profile.id = id.to_owned();
            store.add(profile).unwrap();
        }
        let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
        view.update(cx, |app, _| {
            let names = |app: &RiftApp| {
                app.library_profiles()
                    .into_iter()
                    .map(|p| p.id.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(names(app), ["first", "base", "three", "ten"]);
            app.settings
                .settings_mut()
                .pinned_profiles
                .insert("ten".into());
            assert_eq!(names(app), ["ten", "first", "base", "three"]);
            app.search_query = "ifly".into();
            assert_eq!(names(app), ["first", "base", "ten", "three"]);
        });
    }

    #[gpui::test]
    fn connection_menu_opens_right_and_flips_at_window_edges(cx: &mut gpui::TestAppContext) {
        let (view, cx) =
            cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::with_starter_profiles(), cx));
        cx.simulate_resize(gpui::size(px(1080.), px(650.)));
        cx.run_until_parked();
        let row = cx.debug_bounds("open-local-default").unwrap();
        let at = row.center();
        cx.simulate_mouse_down(at, MouseButton::Right, gpui::Modifiers::none());
        cx.run_until_parked();
        let popup = cx.debug_bounds("workspace-popup").unwrap();
        assert!(popup.left() > at.x, "{at:?} {popup:?}");
        let corner = point(px(1068.), px(630.));
        view.update(cx, |app, cx| {
            app.open_menu(Menu::Profile("local-default".into()), corner);
            cx.notify();
        });
        cx.run_until_parked();
        let popup = cx.debug_bounds("workspace-popup").unwrap();
        assert!(
            popup.right() < corner.x && popup.bottom() <= corner.y,
            "{popup:?}"
        );
    }

    #[gpui::test]
    fn titlebar_keeps_native_controls_and_search_reachable_with_many_sessions(
        cx: &mut gpui::TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut app = RiftApp::new(ProfileStore::with_starter_profiles(), cx);
            app.ui.unified_titlebar = true;
            window.focus(&app.focus_handle, cx);
            app
        });
        for count in [0, 1, 12] {
            view.update(cx, |app, cx| {
                while app.tabs.len() < count {
                    let id = app.alloc_tab_id();
                    let mut tab = WorkspaceTab::new_session(id, None);
                    tab.title = format!("有非常长的标题的会话 {id}");
                    app.tabs.push(tab);
                }
                cx.notify();
            });
            for width in [500., 640., 680., 800., 860., 1260., 1920.] {
                cx.simulate_resize(gpui::size(px(width), px(540.)));
                cx.run_until_parked();
                let bounds = |cx: &mut gpui::VisualTestContext, id| {
                    cx.debug_bounds(id)
                        .unwrap_or_else(|| panic!("missing {id}"))
                };
                let nav = bounds(cx, "show-connections");
                let plus = bounds(cx, "btn-new-session");
                let bar = bounds(cx, "workspace-titlebar");
                let search = bounds(cx, "library-search-box");
                let new = bounds(cx, "btn-new-profile");
                let drag = bounds(cx, "titlebar-drag-area");
                assert!(nav.left() >= px(84.));
                assert!(search.top() >= bar.bottom());
                assert!(plus.right() <= drag.left() && drag.size.width >= px(16.));
                assert!(
                    search.left() >= bar.left() && search.size.width >= px(70.),
                    "width={width} count={count}: search={search:?}"
                );
                assert!(new.right() <= bar.right() && new.left() >= search.right());
                assert_eq!(new.center().y, search.center().y);
                assert_eq!(cx.debug_bounds("library-sidebar").is_some(), width >= 850.);
                if count > 0 {
                    let tabs = bounds(cx, "workspace-tabs");
                    assert!(
                        tabs.right() <= plus.left() && tabs.size.width >= px(67.),
                        "width={width} count={count}: tabs={tabs:?}"
                    );
                }
            }
        }
        cx.simulate_resize(gpui::size(px(500.), px(540.)));
        cx.run_until_parked();
        // At minimum width, folders are still directly accessible.
        {
            let selector = "group-menu";
            let at = cx.debug_bounds(selector).unwrap().center();
            cx.simulate_click(at, gpui::Modifiers::none());
            cx.run_until_parked();
        }
        let group_search = cx.debug_bounds("group-query").unwrap();
        assert!(group_search.left() >= px(0.) && group_search.right() <= px(500.));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("workspace-overlay").is_none());
        let center = cx.debug_bounds("connection-search").unwrap().center();
        cx.simulate_click(center, gpui::Modifiers::none());
        cx.simulate_input("本机");
        cx.run_until_parked();
        assert!(cx.debug_bounds("clear-search").is_some());
        assert!(cx.debug_bounds("open-local-default").is_some());
        let at = cx.debug_bounds("btn-new-profile").unwrap().center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("new-profile-modal-card").is_some());
    }
}

//! Library folders are independent of both the protocol selector and sessions.
use super::*;

#[derive(Clone, Default, PartialEq)]
enum Scope {
    #[default]
    All,
    Ungrouped,
    Named(String),
}

impl Scope {
    fn label(&self) -> &str {
        match self {
            Self::All => "全部分组",
            Self::Ungrouped => "未分组",
            Self::Named(name) => name,
        }
    }
    fn matches(&self, p: &ConnectionProfile) -> bool {
        match self {
            Self::All => true,
            Self::Ungrouped => p.group.is_none(),
            Self::Named(name) => p.group.as_ref() == Some(name),
        }
    }
}

#[derive(Clone, Default)]
enum Mode {
    #[default]
    Browse,
    Add,
    Rename(String),
    Remove(String),
}

#[derive(Default)]
pub(in crate::app) struct Groups {
    selected: Scope,
    pub(in crate::app) input: String,
    mode: Mode,
    error: Option<String>,
    cursor: usize,
    scroll: ScrollHandle,
    cards: ScrollHandle,
}

impl Groups {
    pub(in crate::app) fn selected_name(&self) -> Option<&str> {
        match &self.selected {
            Scope::Named(name) => Some(name),
            _ => None,
        }
    }
    pub(super) fn filtered(&self) -> bool {
        self.selected != Scope::All
    }
    pub(super) fn matches(&self, p: &ConnectionProfile) -> bool {
        self.selected.matches(p)
    }
    pub(in crate::app) fn reset_cursor(&mut self) {
        self.error = None;
        self.cursor = 0;
        self.scroll.set_offset(Default::default());
    }
    fn options(&self, store: &ProfileStore) -> Vec<Scope> {
        let query = self.input.trim().to_lowercase();
        [Scope::All, Scope::Ungrouped]
            .into_iter()
            .chain(store.groups().iter().cloned().map(Scope::Named))
            .filter(|g| g.label().to_lowercase().contains(&query))
            .collect()
    }
}

impl RiftApp {
    fn group_mode(&mut self, mode: Mode) {
        let state = &mut self.ui.groups;
        state.input = match &mode {
            Mode::Rename(old) => old.clone(),
            _ => String::new(),
        };
        self.focused_target = if matches!(mode, Mode::Remove(_)) {
            FocusedTarget::None
        } else {
            FocusedTarget::GroupQuery
        };
        state.mode = mode;
        state.reset_cursor();
        if matches!(state.mode, Mode::Browse)
            && let Some(i) = state
                .options(&self.store)
                .iter()
                .position(|choice| *choice == state.selected)
        {
            state.cursor = i;
            state.scroll.scroll_to_item(i);
        }
        self.sync_text_editor();
        self.text_editor.select_all();
    }

    fn choose_group(&mut self, scope: Scope) {
        let index = match &scope {
            Scope::Named(name) => self.store.groups().iter().position(|s| s == name),
            Scope::Ungrouped => Some(self.store.groups().len()),
            Scope::All => None,
        };
        if let Some(i) = index {
            self.ui.groups.cards.scroll_to_item(i);
        }
        self.ui.groups.selected = scope;
        self.reset_library_cursor();
        self.restore_workspace_focus();
    }

    pub(super) fn clear_group_filter(&mut self) {
        self.ui.groups.selected = Scope::All;
        self.reset_library_cursor();
    }

    fn commit_group(&mut self) {
        let name = self.ui.groups.input.trim().to_owned();
        let mut next = self.store.clone();
        let current = self.ui.groups.selected.clone();
        let (write, selected) = match &self.ui.groups.mode {
            Mode::Add | Mode::Browse => (next.create_group(&name), Scope::Named(name)),
            Mode::Rename(old) => {
                let was_selected = self.ui.groups.selected_name() == Some(old.as_str());
                (
                    next.rename_group(old, &name),
                    if was_selected {
                        Scope::Named(name)
                    } else {
                        current
                    },
                )
            }
            Mode::Remove(old) => {
                let was_selected = self.ui.groups.selected_name() == Some(old.as_str());
                (
                    next.remove_group(old),
                    if was_selected { Scope::All } else { current },
                )
            }
        };
        if let Err(e) = write.and_then(|_| next.save()) {
            self.ui.groups.error = Some(e.to_string());
            return;
        }
        self.store = next;
        self.choose_group(selected);
    }

    pub(super) fn groups_key(&mut self, key: &str) -> bool {
        let browsing = matches!(self.ui.groups.mode, Mode::Browse);
        match key {
            "escape" if browsing => self.restore_workspace_focus(),
            "escape" => self.group_mode(Mode::Browse),
            "up" | "down" if browsing => {
                let state = &mut self.ui.groups;
                let last = state.options(&self.store).len().saturating_sub(1);
                state.cursor = if key == "up" {
                    state.cursor.saturating_sub(1)
                } else {
                    (state.cursor + 1).min(last)
                };
                state.scroll.scroll_to_item(state.cursor);
            }
            "enter" if browsing => {
                let state = &self.ui.groups;
                if let Some(scope) = state.options(&self.store).into_iter().nth(state.cursor) {
                    self.choose_group(scope);
                } else if !state.input.trim().is_empty() {
                    self.commit_group();
                }
            }
            "enter" => self.commit_group(),
            "tab" => (),
            _ => return self.focused_target != FocusedTarget::GroupQuery,
        }
        true
    }

    pub(super) fn start_group_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.group_mode(Mode::Browse);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn has_group_cards(&self) -> bool {
        !self.store.groups().is_empty() || self.ui.groups.filtered()
    }

    pub(super) fn library_group_cards(
        &self,
        width: f32,
        total: usize,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut counts = std::collections::BTreeMap::new();
        for profile in self.store.profiles() {
            *counts.entry(profile.group.as_deref()).or_insert(0usize) += 1;
        }
        let cards = self.store.groups().iter().cloned().map(Scope::Named).chain(
            (counts.contains_key(&None) || self.ui.groups.selected == Scope::Ungrouped)
                .then_some(Scope::Ungrouped),
        );
        let gap = 10.;
        let columns = (((width + gap) / 212.).floor() as usize).max(1);
        let card_width = ((width + gap) / columns as f32 - gap).min(285.);
        let mut list = library::element("library-group-cards")
            .flex()
            .flex_shrink_0()
            .min_w(px(0.))
            .h(px(56.))
            .gap(px(gap))
            .overflow_x_scroll()
            .overflow_y_hidden()
            .track_scroll(&self.ui.groups.cards);
        let mut len = 0;
        for scope in cards {
            len += 1;
            let (selector, group) = match &scope {
                Scope::Named(name) => (format!("group-card-name-{name}"), Some(name.as_str())),
                Scope::Ungrouped => ("group-card-none".to_owned(), None),
                Scope::All => continue,
            };
            let count = counts.get(&group).copied().unwrap_or_default();
            let active = self.ui.groups.selected == scope;
            let tint = if active { p.accent } else { p.text_primary };
            let mark = if group.is_none() {
                Icon::Folder
            } else {
                Icon::Grid
            };
            list = list.child(
                library::element(selector)
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(10.))
                    .w(px(card_width))
                    .h_full()
                    .px(px(12.))
                    .rounded(px(10.))
                    .button_motion()
                    .border_1()
                    .border_color(if active {
                        p.accent.opacity(0.54)
                    } else {
                        p.border.opacity(0.3)
                    })
                    .bg(if active { p.accent_soft } else { p.bg_surface })
                    .hover(move |s| {
                        s.bg(if active {
                            p.accent_soft
                        } else {
                            p.bg_surface_alt
                        })
                        .border_color(p.accent.opacity(0.56))
                    })
                    .child(
                        div()
                            .size(px(32.))
                            .rounded(px(9.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(p.accent.opacity(if active { 0.21 } else { 0.12 }))
                            .child(mark.draw(17., p.accent)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_color(tint)
                                    .text_size(px(13.))
                                    .line_height(px(17.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .truncate()
                                    .child(scope.label().to_owned()),
                            )
                            .child(
                                div()
                                    .text_color(p.text_muted)
                                    .text_size(px(11.))
                                    .line_height(px(14.))
                                    .child(format!("{count} 个连接")),
                            ),
                    )
                    .when(active, |s| s.child(Icon::Check.draw(15., p.accent)))
                    .on_click(cx.listener(move |app, _, window, cx| {
                        let next = if app.ui.groups.selected == scope {
                            Scope::All
                        } else {
                            scope.clone()
                        };
                        app.choose_group(next);
                        app.show_library(window, cx);
                    })),
            );
        }
        let mut header = div().flex().items_center().h(px(29.)).gap(px(5.)).child(
            div()
                .flex_1()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child("分组"),
        );
        if len > columns {
            for (id, icon, title, sign) in [
                ("groups-prev", Icon::Back, "上一页分组", 1.),
                ("groups-next", Icon::Chevron, "下一页分组", -1.),
            ] {
                header = header.child(
                    icon_button(
                        id,
                        icon,
                        title,
                        p,
                        cx.listener(move |app, _, _, cx| {
                            let scroll = &app.ui.groups.cards;
                            let end = scroll.max_offset().x;
                            let x = (scroll.offset().x
                                + px(sign * columns as f32 * (card_width + gap)))
                            .max(-end)
                            .min(px(0.));
                            scroll.set_offset(point(x, px(0.)));
                            cx.notify();
                        }),
                    )
                    .size(px(24.)),
                );
            }
        }
        header = header.child(self.groups_button(0., p, cx));
        let filtered = self.ui.groups.filtered();
        let title = if filtered {
            self.ui.groups.selected.label()
        } else {
            "全部连接"
        };
        let subtitle = library::element("library-results-title")
            .mt(px(10.))
            .h(px(24.))
            .flex()
            .items_center()
            .gap(px(7.))
            .child(
                div()
                    .truncate()
                    .min_w(px(0.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .text_size(px(13.))
                    .child(title.to_owned()),
            )
            .child(
                div()
                    .text_color(p.text_muted)
                    .text_size(px(11.))
                    .child(total.to_string()),
            )
            .when(filtered, |s| {
                s.child(
                    icon_button(
                        "clear-group",
                        Icon::Close,
                        "显示全部分组",
                        p,
                        cx.listener(|app, _, window, cx| {
                            app.clear_group_filter();
                            app.show_library(window, cx);
                        }),
                    )
                    .size(px(21.)),
                )
            });
        div()
            .mt(px(10.))
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(6.))
            .child(header)
            .child(list)
            .child(subtitle)
    }

    pub(super) fn groups_button(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let scope = &self.ui.groups.selected;
        let selected = self.ui.groups.filtered();
        let show_label = selected && width >= 580.;
        let color = if selected { p.accent } else { p.text_secondary };
        div()
            .id("group-menu")
            .debug_selector(|| "group-menu".into())
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .h(px(31.))
            .px(px(if width < 365. { 5. } else { 7. }))
            .rounded(px(7.))
            .button_motion()
            .text_color(color)
            .text_size(px(12.))
            .when(selected, |s| s.bg(p.accent_soft))
            .hover(move |s| s.bg(p.bg_elevated))
            .tooltip(hint(format!("{}  ·  筛选与管理分组", scope.label()), p))
            .child(
                if width == 0. {
                    Icon::More
                } else {
                    Icon::Folder
                }
                .draw(16., color),
            )
            .when(show_label, |s| {
                s.child(
                    div()
                        .max_w(px(82.))
                        .truncate()
                        .child(scope.label().to_owned()),
                )
            })
            .when(width >= 510., |s| s.child(Icon::Down.draw(12., color)))
            .on_click(cx.listener(|app, e: &ClickEvent, window, cx| {
                app.open_menu(Menu::Groups, e.position() + point(px(18.), px(16.)));
                app.start_group_menu(window, cx);
            }))
    }

    pub(super) fn groups_popup(
        &self,
        panel: gpui::Stateful<gpui::Div>,
        height: Pixels,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let state = &self.ui.groups;
        let browsing = matches!(state.mode, Mode::Browse);
        let mut panel = panel
            .w(px(280.))
            .max_h((height - px(BAR + 8.)).max(px(152.)))
            .p(px(8.))
            .gap(px(7.));
        if let Mode::Remove(name) = &state.mode {
            panel = panel
                .child(
                    div()
                        .px(px(6.))
                        .py(px(4.))
                        .truncate()
                        .child(format!("移除分组「{name}」？")),
                )
                .child(
                    div()
                        .px(px(6.))
                        .text_color(p.text_secondary)
                        .text_size(px(12.))
                        .child("组内连接将移至「未分组」。"),
                );
        } else {
            let placeholder = match state.mode {
                Mode::Browse => "搜索分组",
                Mode::Rename(_) => "新的分组名称",
                _ => "分组名称",
            };
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .flex_shrink_0()
                    .child(self.render_row_input_box(
                        "group-query",
                        FocusedTarget::GroupQuery,
                        &state.input,
                        placeholder,
                        p,
                        cx,
                    ))
                    .when(browsing, |s| {
                        s.child(icon_button(
                            "group-add",
                            Icon::FolderAdd,
                            "新建分组",
                            p,
                            cx.listener(|app, _, _, cx| {
                                let query = app.ui.groups.input.trim().to_owned();
                                app.group_mode(Mode::Add);
                                app.ui.groups.input = query;
                                app.sync_text_editor();
                                cx.notify();
                            }),
                        ))
                    }),
            );
        }
        if browsing {
            let mut list = div()
                .id("group-options")
                .flex()
                .flex_col()
                .min_h(px(0.))
                .max_h(px(360.))
                .overflow_y_scroll()
                .track_scroll(&state.scroll);
            let options = state.options(&self.store);
            let mut counts = std::collections::HashMap::new();
            for profile in self.store.profiles() {
                *counts.entry(profile.group.as_deref()).or_insert(0_usize) += 1;
            }
            for (i, scope) in options.iter().enumerate() {
                let selected = &state.selected == scope;
                let count = match scope {
                    Scope::All => self.store.len(),
                    Scope::Ungrouped => counts.get(&None).copied().unwrap_or(0),
                    Scope::Named(name) => counts.get(&Some(name.as_str())).copied().unwrap_or(0),
                };
                let pick = scope.clone();
                let id = match scope {
                    Scope::All => "group-all".to_owned(),
                    Scope::Ungrouped => "group-none".to_owned(),
                    Scope::Named(name) => format!("group-option-{name}"),
                };
                let mut row = div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .h(px(34.))
                    .when(
                        i == state.cursor && (!state.input.is_empty() || i > 0),
                        |s| s.bg(p.bg_surface_alt),
                    )
                    .hover(move |s| s.bg(p.bg_elevated))
                    .child(
                        div()
                            .id(SharedString::from(id.clone()))
                            .debug_selector(move || id.clone())
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .h_full()
                            .px(px(7.))
                            .button_motion()
                            .child(if selected {
                                Icon::Check.draw(15., p.accent)
                            } else {
                                Icon::Folder.draw(15., p.text_muted)
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .child(scope.label().to_owned()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(p.text_muted)
                                    .child(count.to_string()),
                            )
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.choose_group(pick.clone());
                                cx.notify();
                            })),
                    );
                if let Scope::Named(name) = scope {
                    let edit = name.clone();
                    let remove = name.clone();
                    row = row
                        .child(
                            icon_button(
                                format!("group-edit-{name}"),
                                Icon::Edit,
                                "重命名分组",
                                p,
                                cx.listener(move |app, _, _, cx| {
                                    app.group_mode(Mode::Rename(edit.clone()));
                                    cx.notify();
                                }),
                            )
                            .size(px(26.)),
                        )
                        .child(
                            icon_button(
                                format!("group-remove-{name}"),
                                Icon::Trash,
                                "移除分组，保留连接",
                                p,
                                cx.listener(move |app, _, _, cx| {
                                    app.group_mode(Mode::Remove(remove.clone()));
                                    cx.notify();
                                }),
                            )
                            .size(px(26.)),
                        );
                }
                list = list.child(row);
            }
            if options.is_empty() {
                list = list.child(action_button(
                    "group-create-query",
                    "新建此分组",
                    false,
                    p,
                    cx.listener(|app, _, _, cx| {
                        app.commit_group();
                        cx.notify();
                    }),
                ));
            }
            panel = panel.child(list);
        } else {
            let remove = matches!(state.mode, Mode::Remove(_));
            panel = panel.child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(action_button(
                        "group-cancel",
                        "取消",
                        false,
                        p,
                        cx.listener(|app, _, _, cx| {
                            app.group_mode(Mode::Browse);
                            cx.notify();
                        }),
                    ))
                    .child(action_button(
                        "group-commit",
                        match state.mode {
                            Mode::Remove(_) => "移除分组",
                            Mode::Rename(_) => "保存",
                            _ => "新建分组",
                        },
                        true,
                        if remove {
                            ThemePalette {
                                accent: p.danger,
                                ..p
                            }
                        } else {
                            p
                        },
                        cx.listener(|app, _, _, cx| {
                            app.commit_group();
                            cx.notify();
                        }),
                    )),
            );
        }
        panel.when_some(state.error.as_ref(), |s, msg| {
            s.child(
                div()
                    .text_size(px(12.))
                    .text_color(p.danger)
                    .child(msg.clone()),
            )
        })
    }
}

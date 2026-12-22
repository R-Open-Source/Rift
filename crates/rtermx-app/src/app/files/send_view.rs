//! The terminal grid stays exactly the same size while picking or dragging.
use super::*;
use crate::{terminal_listing, terminal_view};
use gpui::{Animation, AnimationExt, CursorStyle, ease_out_quint, font};
use rtermx_core::TerminalSnapshot;
use terminal_gestures::overlaps;
use view::{id, pane_label, profile_icon};

pub(super) struct LiftedFile {
    name: String,
    count: usize,
    folder: bool,
    offset: Point<Pixels>,
    palette: ThemePalette,
}

impl LiftedFile {
    pub(super) fn new(
        name: &str,
        folder: bool,
        count: usize,
        offset: Point<Pixels>,
        palette: ThemePalette,
    ) -> Self {
        Self {
            name: name.into(),
            folder,
            count,
            offset,
            palette,
        }
    }
}

impl Render for LiftedFile {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette;
        let icon = if self.folder {
            Icon::FolderSolid
        } else {
            Icon::FileSolid
        };
        let offset = self.offset;
        // GPUI anchors drag roots at the original mouse-down offset. A
        // positioned child keeps the label clear of the actual drop target.
        let pointer = window.mouse_position();
        let viewport = window.viewport_size();
        let width = (self
            .name
            .chars()
            .map(|c| c.width().unwrap_or(1))
            .sum::<usize>() as f32
            * 7.
            + if self.count > 1 { 102. } else { 78. })
        .clamp(128., 308.);
        let left = if pointer.x + px(width + 16.) > viewport.width {
            -width - 12.
        } else {
            16.
        };
        let top = if pointer.y + px(68.) > viewport.height {
            -62.
        } else {
            27.
        };
        let badge = div()
            .absolute()
            .left(offset.x + px(left))
            .top(offset.y + px(top))
            .w(px(width))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .h(px(35.))
            .bg(p.bg_elevated)
            .border_1()
            .border_color(p.accent)
            .rounded(px(9.))
            .shadow_lg()
            .text_size(px(12.))
            .text_color(p.text_primary)
            .child(icon.draw(17., p.accent))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_ellipsis_middle()
                    .child(self.name.clone()),
            )
            .child(
                div()
                    .rounded_full()
                    .h(px(18.))
                    .min_w(px(18.))
                    .px(px(4.))
                    .flex_shrink_0()
                    .text_size(px(11.))
                    .text_color(p.text_on_accent)
                    .font_weight(FontWeight::SEMIBOLD)
                    .bg(p.accent)
                    .flex()
                    .justify_center()
                    .items_center()
                    .when(self.count == 1, |s| {
                        s.child(Icon::Plus.draw(11., p.text_on_accent))
                    })
                    .when(self.count > 1, |s| s.child(self.count.to_string())),
            );
        div().relative().child(badge.with_animation(
            "lift",
            Animation::new(Duration::from_millis(145)).with_easing(ease_out_quint()),
            move |el, t| {
                el.opacity(0.35 + 0.65 * t)
                    .top(offset.y + px(top + 8. * (1. - t)))
            },
        ))
    }
}

fn compact_location(path: &str) -> String {
    let mut parts = path
        .trim_end_matches('/')
        .rsplit('/')
        .filter(|p| !p.is_empty());
    match (parts.next(), parts.next(), parts.next()) {
        (Some(leaf), Some(parent), Some(_)) if path.chars().count() > 28 => {
            format!("…/{parent}/{leaf}")
        }
        _ => path.to_owned(),
    }
}

struct Place {
    target: SendTarget,
    selector: String,
    kind: ProtocolKind,
    name: String,
    path: String,
    online: bool,
}

impl RtermxApp {
    fn choose_terminal_item(
        &mut self,
        tab: u64,
        pid: Option<u32>,
        item: &terminal_listing::ListingItem,
        cwd: Option<&str>,
    ) {
        let mut items = if let Some((pick, false)) = self.file_ui.picked.take()
            && pick.tab == tab
            && pick.pid == pid
        {
            pick.items.to_vec()
        } else {
            Vec::new()
        };
        if let Some(i) = items
            .iter()
            .position(|e| e.name == item.name && e.shares_parent(item))
        {
            if items[i].location() == item.location() {
                items.remove(i);
            } else {
                // The same path can appear repeatedly in terminal history.
                items[i] = item.clone();
            }
        } else {
            items.push(item.clone());
        }
        items.sort_by_key(terminal_listing::ListingItem::location);
        self.terminal_view_state.borrow_mut().clear_selection();
        self.file_ui.picked =
            (!items.is_empty()).then(|| (TerminalPick::new(tab, pid, items.into(), cwd), false));
    }

    pub(in crate::app) fn terminal_links(
        &self,
        tab: &WorkspaceTab,
        screen: &TerminalSnapshot,
        offset_rows: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut links = Vec::new();
        self.file_ui.selection_count.set(0);
        if self.file_ui.selection_drag.is_some() {
            return links;
        }
        let Some(mut listing) = self.terminal_listing(tab, screen) else {
            return links;
        };
        let tab_id = listing.tab;
        let pid = listing.pid;
        let current = self
            .file_ui
            .picked
            .as_ref()
            .map(|(pick, _)| pick)
            .filter(|pick| pick.tab == tab_id && pick.pid == pid);
        // A manual path or a prior selection can outlive the prompt that
        // disambiguated it, e.g. scrolling past the "ls" command line.
        let selected_items = if let Some(pick) = current {
            let visible = pick
                .items
                .iter()
                .filter_map(|item| terminal_view::TerminalViewState::visible_item(item, screen))
                .collect::<Vec<_>>();
            self.terminal_view_state
                .borrow_mut()
                .select_listing_items(&visible);
            visible
        } else {
            Vec::new()
        };
        let items = &mut listing.items;
        for selected in selected_items {
            if let Some(hit) = items.iter_mut().find(|item| item.spans == selected.spans) {
                *hit = selected;
                continue;
            }
            let (row, range) = &selected.spans[0];
            items.retain(|item| {
                !item
                    .spans
                    .iter()
                    .any(|span| selected.spans.iter().any(|s| overlaps(span, s)))
            });
            let idx = items.partition_point(|item| {
                (item.spans[0].0, item.spans[0].1.start) < (*row, range.start)
            });
            items.insert(idx, selected);
        }
        if items.is_empty() {
            return links;
        }
        let (cw, lh) = terminal_view::cell_metrics(
            cx.text_system(),
            &font(self.resolved_terminal_font.clone()),
            px(self.settings.settings().embedded_font_size.clamp(8., 36.)),
        );
        let directory = listing.directory.clone();
        let spans = if current.is_none() {
            self.terminal_view_state.borrow().selection_spans()
        } else {
            Vec::new()
        };
        let selected = listing.in_selection(&spans);
        let text_pick = (!selected.is_empty()).then(|| listing.pick(selected));
        self.file_ui
            .selection_count
            .set(current.or(text_pick.as_ref()).map_or(0, TerminalPick::len));
        let intent = self.file_ui.intent;

        // A user can lift the selection from its highlighted permissions,
        // timestamp or inter-column padding. Keep each filename's hit area
        // separate so Alt / Option only opens the pointed item.
        let mut targets = Vec::new();
        let mut previous_row = None;
        for item in &listing.items {
            for (row, span) in &item.spans {
                let id = if previous_row == Some(*row) {
                    format!("terminal-file-{row}-{}", span.start)
                } else {
                    format!("terminal-file-{row}")
                };
                previous_row = Some(*row);
                targets.push((*row, span.clone(), Some(item), id));
            }
        }
        if text_pick.is_some() {
            let mut gaps = Vec::new();
            for (row, span) in spans {
                let mut start = span.start;
                for (r, range, _, _) in &targets {
                    if *r != row || range.end <= start || range.start >= span.end {
                        continue;
                    }
                    if start < range.start {
                        gaps.push((row, start..range.start));
                    }
                    start = start.max(range.end);
                }
                if start < span.end {
                    gaps.push((row, start..span.end));
                }
            }
            for (row, span) in gaps {
                let id = format!("terminal-selected-{row}-{}", span.start);
                targets.push((row, span, None, id));
            }
        }
        for (row, span, item, selector) in targets {
            let column = span.start;
            let contains = |pick: &&TerminalPick| {
                item.is_none_or(|item| {
                    pick.items
                        .binary_search_by_key(
                            &item.location(),
                            terminal_listing::ListingItem::location,
                        )
                        .is_ok_and(|i| {
                            pick.items[i].display == item.display && pick.items[i].name == item.name
                        })
                })
            };
            let group = current.filter(contains);
            let text_group = text_pick.as_ref().filter(contains);
            let selected = group.is_some();
            let drag = group
                .or(text_group)
                .cloned()
                .unwrap_or_else(|| listing.pick(vec![item.unwrap().clone()]));
            let entity = cx.entity().downgrade();
            let press_item = item.cloned();
            let press_cwd = directory.clone();
            let reveal = intent != TerminalIntent::Copy && item.is_some();
            let highlight =
                intent == TerminalIntent::Drag && text_group.is_some() && item.is_some();
            let cursor = match intent {
                TerminalIntent::Open | TerminalIntent::Select if item.is_some() => {
                    CursorStyle::PointingHand
                }
                TerminalIntent::Drag => CursorStyle::OpenHand,
                _ => CursorStyle::IBeam,
            };
            let margin = if item.is_some() {
                (0.35 * cw).min(3.)
            } else {
                0.
            };
            let left = (column as f32 * cw - margin).max(0.);
            let hit = div()
                .id(SharedString::from(format!(
                    "terminal-link-{tab_id}-{row}-{column}-{}",
                    item.map_or("", |i| i.name.as_str())
                )))
                .debug_selector(move || selector)
                .absolute()
                .top(px((row as f32 + offset_rows) * lh))
                .left(px(left))
                .w(px(span.end as f32 * cw + margin - left))
                .h(px(lh))
                .cursor(cursor)
                .when(reveal && !selected, |s| {
                    s.bg(p.accent.opacity(0.06))
                        .border_b_1()
                        .border_color(p.accent.opacity(0.64))
                })
                .when(selected || highlight, |s| {
                    s.bg(p.accent.opacity(0.18))
                        .border_b_1()
                        .border_color(p.accent)
                        .rounded_t(px(3.))
                })
                .when(
                    selected && self.settings.settings().terminal_animations && !cx.reduce_motion(),
                    |s| {
                        s.child(
                            div()
                                .absolute()
                                .top(px(0.))
                                .bottom(px(0.))
                                .rounded(px(3.))
                                .bg(p.accent.opacity(0.26))
                                .with_animation(
                                    "selection-flash",
                                    Animation::new(Duration::from_millis(180))
                                        .with_easing(ease_out_quint()),
                                    |el, t| {
                                        el.left(relative(0.35 * (1. - t)))
                                            .w(relative(0.30 + 0.70 * t))
                                            .opacity(1. - t)
                                    },
                                ),
                        )
                    },
                )
                .when(reveal, |s| {
                    s.hover(move |s| {
                        s.bg(p.accent.opacity(0.22))
                            .border_b_1()
                            .border_color(p.accent)
                    })
                })
                .capture_any_mouse_down(cx.listener(move |app, e: &MouseDownEvent, window, cx| {
                    if e.button != MouseButton::Left {
                        return;
                    }
                    let action = TerminalIntent::for_modifiers(e.modifiers, cx);
                    match action {
                        TerminalIntent::Copy => {
                            app.begin_terminal_selection(e, press_item.clone(), window, cx)
                        }
                        TerminalIntent::Select | TerminalIntent::Open => {
                            // Consume this press before GPUI arms a file drag.
                            // Releasing a modifier during a gesture must not
                            // turn an open or a toggle into a transfer.
                            cx.stop_propagation();
                            let Some(item) = press_item.as_ref() else {
                                return;
                            };
                            app.cancel_terminal_gesture();
                            app.set_focused_target(FocusedTarget::TerminalViewport);
                            window.focus(&app.focus_handle, cx);
                            if action == TerminalIntent::Open {
                                app.open_terminal_item(
                                    TerminalPick::new(
                                        tab_id,
                                        pid,
                                        Arc::from([item.clone()]),
                                        press_cwd.as_deref(),
                                    ),
                                    cx,
                                );
                            } else {
                                app.choose_terminal_item(tab_id, pid, item, press_cwd.as_deref());
                                cx.notify();
                            }
                        }
                        TerminalIntent::Drag => (),
                    }
                }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|app, _, window, cx| {
                        app.cancel_terminal_gesture();
                        app.set_focused_target(FocusedTarget::TerminalViewport);
                        window.focus(&app.focus_handle, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_drag(drag, move |file, offset, _, cx| {
                    let _ = entity.update(cx, |app, cx| {
                        app.terminal_view_state.borrow_mut().clear_selection();
                        app.file_ui.picked = Some((file.clone(), true));
                        cx.notify();
                    });
                    cx.new(|_| {
                        LiftedFile::new(
                            &file.items[0].name,
                            file.items[0].is_directory(),
                            file.items.len(),
                            offset,
                            p,
                        )
                    })
                });
            links.push(hit.into_any_element());
        }
        links
    }

    fn send_places(&self, pick: &TerminalPick) -> Vec<Place> {
        let mut places = Vec::new();
        let mut connected = std::collections::BTreeSet::new();
        let mut local_paths = std::collections::BTreeSet::new();
        for t in &self.tabs {
            if t.is_transfer()
                && let Some(browser) = t.files()
            {
                for (side, pane) in browser.panes.iter().enumerate() {
                    if pane.choose_server || pane.loading.is_some() {
                        continue;
                    }
                    if let Some(profile) = &pane.profile {
                        connected.insert(profile.id.clone());
                    } else if !local_paths.insert(&pane.current_path) {
                        continue;
                    }
                    let name = pane
                        .profile
                        .as_ref()
                        .map_or_else(|| "本地文件".to_owned(), |cfg| cfg.name.clone());
                    let path = if pane.fs.protocol() == ProtocolKind::S3 {
                        format!(
                            "{}/{}",
                            pane_label(pane),
                            pane.current_path.trim_start_matches('/')
                        )
                    } else {
                        compact_location(&pane.current_path)
                    };
                    places.push(Place {
                        target: SendTarget::Pane(t.id, side, None),
                        selector: format!("send-pane-{}-{side}", t.id),
                        kind: pane.fs.protocol(),
                        name,
                        path,
                        online: true,
                    });
                }
                if matches!(t.kind, TabKind::FileBrowser { .. }) {
                    continue;
                }
            }
            if let Some(source) = &t.source_profile {
                connected.insert(source.id.clone());
            }
            if t.id == pick.tab || send::default_side(t).is_none() {
                continue;
            }
            let path = t
                .files()
                .filter(|b| !b.panes[RIGHT].choose_server)
                .map(|b| b.panes[RIGHT].current_path.clone())
                .or_else(|| {
                    t.source_profile
                        .as_ref()
                        .map(ConnectionProfile::endpoint_summary)
                })
                .unwrap_or_else(|| "会话目录".into());
            places.push(Place {
                target: SendTarget::Session(t.id),
                selector: format!("send-session-{}", t.id),
                kind: t.protocol(),
                name: t.display_title(),
                path,
                online: !matches!(t.kind, TabKind::RemoteProfile { .. }),
            });
        }
        if !places.iter().any(|d| d.kind == ProtocolKind::LocalTerminal) {
            places.push(Place {
                target: SendTarget::Local,
                selector: "send-home".into(),
                kind: ProtocolKind::LocalTerminal,
                name: "本地文件".into(),
                path: "主目录".into(),
                online: true,
            });
        }
        places.sort_by_key(|d| d.kind == ProtocolKind::LocalTerminal);
        for profile in self.store.profiles().iter().filter(|pr| {
            !connected.contains(&pr.id)
                && (pr.kind() == ProtocolKind::Ssh || pr.kind().supports_filesystem())
        }) {
            places.push(Place {
                target: SendTarget::Saved(profile.id.clone()),
                selector: format!("send-saved-{}", profile.id),
                kind: profile.kind(),
                name: profile.name.clone(),
                path: profile.endpoint_summary(),
                online: false,
            });
        }
        places
    }

    pub(in crate::app) fn terminal_targets(
        &self,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (pick, dragging) = self.file_ui.picked.as_ref()?;
        // Do not cover other filenames while the user is adding to a selection.
        if !dragging && self.file_ui.intent != TerminalIntent::Copy {
            return None;
        }
        let mut list = id("send-targets")
            .overflow_y_scroll()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(2.));
        for place in self.send_places(pick) {
            let clicked = pick.clone();
            let dest = place.target;
            let target = dest.clone();
            list = list.child(
                id(place.selector)
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(9.))
                    .h(px(49.))
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(p.border.opacity(0.))
                    .button_motion()
                    .hover(move |s| s.bg(p.bg_surface_alt))
                    .drag_over::<TerminalPick>(move |s, _, _, _| {
                        s.bg(p.accent_soft).border_color(p.accent)
                    })
                    .on_drop(cx.listener(move |app, f: &TerminalPick, _, cx| {
                        app.send_to(f, target.clone(), cx)
                    }))
                    .on_click(
                        cx.listener(move |app, _, _, cx| app.send_to(&clicked, dest.clone(), cx)),
                    )
                    .child(profile_icon(place.kind, p))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(place.name),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .line_height(px(16.))
                                    .text_color(p.text_muted)
                                    .child(place.path),
                            ),
                    )
                    .when(place.online, |s| s.child(dot(p.success)))
                    .when(!place.online, |s| {
                        s.child(Icon::Chevron.draw(14., p.text_muted))
                    }),
            );
        }
        let card = id("terminal-targets")
            .absolute()
            .right(px(18.))
            .bottom(px(46.))
            .w(px(308.))
            .max_w(relative(0.92))
            .max_h(relative(0.78))
            .p(px(7.))
            .occlude()
            .bg(p.bg_surface)
            .rounded(px(13.))
            .border_1()
            .border_color(p.border_focus.opacity(0.55))
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(5.))
            .text_color(p.text_primary)
            .text_size(px(12.))
            .child(
                div()
                    .flex()
                    .h(px(33.))
                    .flex_shrink_0()
                    .items_center()
                    .pl(px(9.))
                    .gap(px(8.))
                    .child(Icon::Transfer.draw(16., p.accent))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("发送到"))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_ellipsis_middle()
                            .text_color(p.text_muted)
                            .child(if pick.items.len() == 1 {
                                pick.label()
                            } else {
                                format!("已选 {} 项", pick.items.len())
                            }),
                    )
                    .when(*dragging, |s| {
                        s.child(
                            div()
                                .text_size(px(11.))
                                .pr(px(5.))
                                .text_color(p.text_muted)
                                .child("Esc"),
                        )
                    })
                    .when(!*dragging, |s| {
                        s.child(icon_button(
                            "send-close",
                            Icon::Close,
                            "收起   Esc",
                            p,
                            cx.listener(|app, _, _, cx| {
                                app.file_ui.picked = None;
                                app.terminal_view_state.borrow_mut().clear_selection();
                                cx.notify();
                            }),
                        ))
                    }),
            )
            .child(list);
        Some(
            card.with_animation(
                "reveal-targets",
                Animation::new(Duration::from_millis(180)).with_easing(ease_out_quint()),
                |el, t| el.bottom(px(34. + 12. * t)).opacity(0.45 + 0.55 * t),
            )
            .into_any_element(),
        )
    }

    fn send_directory_field(
        &self,
        draft: &send::PathDialog,
        field: FocusedTarget,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let from = field == FocusedTarget::SendFrom;
        let (name, browse, value, placeholder) = if from {
            (
                "send-from",
                "send-browse-from",
                &draft.pick.directory,
                "输入文件所在目录，如 /srv/scripts",
            )
        } else {
            (
                "send-to",
                "send-browse-to",
                &draft.destination.as_ref().unwrap().directory,
                "输入目标目录",
            )
        };
        let picker = draft.picker.as_ref().filter(|r| r.field == field);
        let mut box_ = div().flex().flex_col().gap(px(5.)).flex_shrink_0().child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .min_w(px(0.))
                        .flex_1()
                        .child(self.render_col_input_box(name, field, value, placeholder, p, cx)),
                )
                .child(
                    icon_button(
                        browse,
                        if picker.is_some() {
                            Icon::Close
                        } else {
                            Icon::Folder
                        },
                        if picker.is_some() {
                            "收起目录"
                        } else {
                            "浏览目录"
                        },
                        p,
                        cx.listener(move |app, _, _, cx| {
                            app.browse_send_directory(field, None, cx)
                        }),
                    )
                    .size(px(33.))
                    .bg(if picker.is_some() {
                        p.accent_soft
                    } else {
                        p.bg_surface_alt
                    }),
                ),
        );
        if let Some(picker) = picker {
            let (status, color) = match (picker.loading, from, picker.found) {
                (true, _, _) => ("正在读取…", p.text_muted),
                (_, true, _) if draft.pick.mixed => ("选择相对路径的起始目录", p.text_secondary),
                (_, true, true) => ("已找到所选项目", p.success),
                (_, true, false) => ("当前目录没有所选项目", p.warning),
                (_, false, _) => ("选择目标目录", p.text_secondary),
            };
            let parent = picker.parent.clone();
            let mut head = div()
                .h(px(30.))
                .px(px(7.))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_color(color)
                        .text_size(px(12.))
                        .flex_1()
                        .truncate()
                        .child(status),
                );
            if let Some(path) = parent {
                head = head.child(
                    id("send-parent")
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .button_motion()
                        .text_size(px(12.))
                        .text_color(p.accent)
                        .child(Icon::Up.draw(13., p.accent))
                        .child("上一级")
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.browse_send_directory(field, Some(path.clone()), cx)
                        })),
                );
            }
            let count = picker.folders.len();
            let mut panel = div()
                .rounded(px(7.))
                .overflow_hidden()
                .flex()
                .flex_col()
                .bg(p.bg_input)
                .border_1()
                .border_color(p.border)
                .child(head);
            if count > 0 {
                panel = panel.child(
                    gpui::uniform_list(
                        "send-folders",
                        count,
                        cx.processor(move |app, range: std::ops::Range<usize>, _, cx| {
                            let Some(Popup::Paths(draft)) = &app.file_ui.popup else {
                                return vec![];
                            };
                            let Some(picker) = draft.picker.as_ref().filter(|p| p.field == field)
                            else {
                                return vec![];
                            };
                            let dir = if from {
                                &draft.pick.directory
                            } else {
                                let Some(dest) = &draft.destination else {
                                    return vec![];
                                };
                                &dest.directory
                            };
                            range
                                .filter_map(|idx| {
                                    let name = picker.folders.get(idx)?;
                                    let kind = if from {
                                        app.tabs
                                            .iter()
                                            .find(|tab| tab.id == draft.pick.tab)?
                                            .protocol()
                                    } else {
                                        app.file_pane(draft.destination.as_ref()?.side)?
                                            .fs
                                            .protocol()
                                    };
                                    let path = transfer::child_path(kind, dir, name).ok()?;
                                    Some(
                                        id(format!("send-folder-{name}"))
                                            .flex()
                                            .h(px(29.))
                                            .items_center()
                                            .gap(px(8.))
                                            .px(px(9.))
                                            .button_motion()
                                            .hover(move |s| s.bg(p.bg_elevated))
                                            .child(Icon::FolderSolid.draw(15., p.accent))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.))
                                                    .truncate()
                                                    .child(name.clone()),
                                            )
                                            .child(Icon::Chevron.draw(12., p.text_muted))
                                            .on_click(cx.listener(move |app, _, _, cx| {
                                                app.browse_send_directory(
                                                    field,
                                                    Some(path.clone()),
                                                    cx,
                                                )
                                            }))
                                            .into_any_element(),
                                    )
                                })
                                .collect::<Vec<AnyElement>>()
                        }),
                    )
                    .w_full()
                    .h(px(29. * count.min(4) as f32)),
                );
            }
            box_ = box_.child(panel);
        }
        box_
    }

    pub(super) fn send_details(
        &self,
        draft: &send::PathDialog,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let item = &draft.pick.items[0];
        let count = draft.pick.items.len();
        let source = self.tabs.iter().find(|t| t.id == draft.pick.tab).unwrap();
        let pane = draft
            .destination
            .as_ref()
            .and_then(|d| self.file_pane(d.side));
        let label = |kind: ProtocolKind, name: String, role: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(profile_icon(kind, p))
                .child(div().text_color(p.text_muted).child(role))
                .child(div().flex_1().min_w(px(0.)).truncate().child(name))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .pb(px(4.))
                    .child(
                        (if pane.is_some() {
                            Icon::Transfer
                        } else {
                            Icon::Eye
                        })
                        .draw(18., p.accent),
                    )
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if pane.is_none() {
                                "打开 SSH 文件或目录".into()
                            } else if count > 1 {
                                format!("发送 {count} 项")
                            } else {
                                match item.kind {
                                    Some(FileKind::Directory) => "发送文件夹",
                                    Some(FileKind::File) => "发送文件",
                                    _ => "发送文件或文件夹",
                                }
                                .to_owned()
                            }),
                    ),
            )
            .child(label(
                source.protocol(),
                source.display_title(),
                if draft.pick.mixed && draft.pick.needs_base() {
                    "起始目录"
                } else {
                    "源目录"
                },
            ))
            .when(draft.pick.needs_base(), |s| {
                s.child(self.send_directory_field(draft, FocusedTarget::SendFrom, p, cx))
            })
            .when(
                draft.pick.needs_base() && !draft.pick.reported && draft.picker.is_none(),
                |s| {
                    s.child(
                        div()
                            .text_color(p.warning)
                            .text_size(px(12.))
                            .child("终端未报告当前目录，可点右侧文件夹选择源目录。"),
                    )
                },
            )
            .child(
                id("send-files")
                    .max_h(px(133.))
                    .overflow_y_scroll()
                    .flex_shrink_0()
                    .rounded(px(7.))
                    .bg(p.bg_surface_alt)
                    .p(px(5.))
                    .children(draft.pick.items.iter().enumerate().map(|(i, item)| {
                        let display = if draft.pick.mixed {
                            draft.pick.parent(item).map_or_else(
                                || item.name.clone(),
                                |path| format!("{}/{}", path.trim_end_matches('/'), item.name),
                            )
                        } else {
                            item.name.clone()
                        };
                        div()
                            .h(px(30.))
                            .px(px(6.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                (if item.is_directory() {
                                    Icon::FolderSolid
                                } else {
                                    Icon::FileSolid
                                })
                                .draw(16., p.accent),
                            )
                            .child(
                                id(if i == 0 {
                                    "send-filename".into()
                                } else {
                                    format!("send-filename-{i}")
                                })
                                .min_w(px(0.))
                                .flex_1()
                                .truncate()
                                .text_ellipsis_middle()
                                .tooltip(hint(display.clone(), p))
                                .child(display),
                            )
                            .when_some(item.bytes, |s, n| {
                                s.child(
                                    div()
                                        .text_color(p.text_muted)
                                        .text_size(px(12.))
                                        .child(format_bytes(n)),
                                )
                            })
                    })),
            )
            .when(pane.is_none(), |s| {
                s.child(div()
                    .text_size(px(12.))
                    .text_color(p.text_secondary)
                    .child(match item.kind {
                        Some(FileKind::File) => "本地编辑器保存后自动回传到当前 SSH 主机。远端文件有变动时会暂停并提示。",
                        Some(FileKind::Directory) => "将下载并打开文件夹快照。需要自动回传时，请单独打开要编辑的文件。",
                        _ => "单个文件在本地保存后自动回传。文件夹会下载完整快照，目录内的改动不会回传。",
                    }))
            })
            .when_some(pane, |s, pane| {
                s.child(label(pane.fs.protocol(), pane_label(pane), "目标目录"))
                    .child(self.send_directory_field(draft, FocusedTarget::SendTo, p, cx))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.text_muted)
                            .child("保留源文件，遇到同名文件时停止。"),
                    )
            })
    }
}

//! Connection field menus render above the form's scroll area. Attach to the
//! actual field bounds so that menus near the bottom edge open upwards.
use super::choices::Choice;
use super::*;
use gpui::{Anchor, Bounds, Pixels, SharedString, Size, anchored, canvas, point};
use std::{cell::RefCell, rc::Rc};

type Rect = Bounds<Pixels>;

#[derive(Default, Clone)]
pub(super) struct Anchors(Rc<RefCell<Vec<(Picker, Rect)>>>);

impl Anchors {
    pub(super) fn marker(&self, kind: Picker) -> impl IntoElement + use<> {
        let anchors = self.clone();
        canvas(
            move |bounds, window, _| {
                let mut fields = anchors.0.borrow_mut();
                if let Some((_, prev)) = fields.iter_mut().find(|(field, _)| *field == kind) {
                    if *prev != bounds {
                        *prev = bounds;
                        // On resize the next frame anchors the open menu to its new field.
                        window.request_animation_frame();
                    }
                } else {
                    fields.push((kind, bounds));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    fn field(&self, kind: Picker) -> Option<Rect> {
        self.0
            .borrow()
            .iter()
            .find(|(key, _)| *key == kind)
            .map(|(_, bounds)| *bounds)
    }
}

fn control(id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div().id(id.clone()).debug_selector(move || id.to_string())
}

impl RiftApp {
    fn selected_choice(&self, choice: &Choice) -> bool {
        match choice {
            Choice::Gateway(id) => self.draft.jump_profile_id.as_ref() == Some(id),
            Choice::Identity(id) => self
                .host_form
                .selected
                .as_ref()
                .is_some_and(|s| s.id == id.id),
            Choice::PrivateKey(path) => {
                self.local_key_path(std::path::Path::new(&self.draft.key_path)) == *path
            }
            Choice::Group(name) => self.draft.group == *name && self.host_form.search.is_empty(),
            Choice::Tag(name) => {
                self.draft
                    .tags
                    .split([',', '，'])
                    .any(|t| t.trim().to_lowercase() == name.to_lowercase())
                    && self.host_form.search.is_empty()
            }
            Choice::Field(_, value) => self.host_form.current_value.as_ref() == Some(value),
        }
    }

    pub(super) fn toggle_picker(
        &mut self,
        kind: Picker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host_form.picker == Some(kind) {
            self.close_host_picker();
        } else {
            if kind == Picker::Key {
                self.refresh_local_keys(cx);
            }
            self.host_form.picker = Some(kind);
            self.host_form.search.clear();
            self.host_form.cursor = 0;
            self.host_form.choices_scroll.set_offset(Default::default());
            self.focused_target = if kind.separate_search() {
                FocusedTarget::HostPickerSearch
            } else {
                kind.input().unwrap()
            };
            self.host_form.current_value = if matches!(kind, Picker::Value(_)) {
                self.focused_string_mut().cloned()
            } else {
                None
            };
            if kind != Picker::Tags
                && let Some(i) = self
                    .choices(kind)
                    .iter()
                    .position(|r| self.selected_choice(&r.choice))
            {
                self.host_form.cursor = i;
                self.host_form.choices_scroll.scroll_to_item(i);
            }
            self.sync_text_editor();
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(in crate::app) fn show_input_menu(
        &mut self,
        field: FocusedTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(kind) = self.input_picker(field)
            && matches!(kind, Picker::Group | Picker::Tags)
            && self.host_form.picker != Some(kind)
        {
            self.toggle_picker(kind, window, cx);
        } else if self
            .host_form
            .picker
            .is_some_and(|k| k.separate_search() || k.input() != Some(field))
        {
            self.close_host_picker();
        }
    }

    pub(in crate::app) fn filter_choices(&mut self) {
        let Some(kind) = self.host_form.picker else {
            return;
        };
        if !kind.separate_search() && kind.input() == Some(self.focused_target) {
            let input = self.focused_string_mut().cloned().unwrap_or_default();
            self.host_form.search = if kind == Picker::Tags {
                input
                    .rsplit([',', '，'])
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned()
            } else {
                input
            };
        }
        self.host_form.cursor = 0;
        self.host_form.choices_scroll.set_offset(Default::default());
    }

    fn adding_metadata(&self, picker: Picker) -> bool {
        matches!(picker, Picker::Group | Picker::Tags)
            && self.focused_target == FocusedTarget::HostPickerSearch
    }

    fn accept_metadata(&mut self, kind: Picker) {
        let name = self.host_form.search.trim().to_owned();
        if name.is_empty() {
            return;
        }
        if kind == Picker::Group {
            self.pick(Choice::Group(name));
        } else {
            self.host_form.search.clear();
            let mut tags = self
                .draft
                .tags
                .split([',', '，'])
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.trim().to_owned())
                .collect::<Vec<_>>();
            for label in name
                .split([',', '，'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !tags
                    .iter()
                    .any(|t| t.to_lowercase() == label.to_lowercase())
                {
                    tags.push(label.to_owned());
                }
            }
            self.draft.tags = tags.join(", ");
            self.close_host_picker();
        }
    }

    pub(in crate::app) fn host_picker_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(kind) = self.host_form.picker else {
            if key == "down"
                && let Some(picker) = self.input_picker(self.focused_target)
            {
                self.toggle_picker(picker, window, cx);
                return true;
            }
            return false;
        };
        match key {
            "enter" if self.adding_metadata(kind) => self.accept_metadata(kind),
            "escape" => self.close_host_picker(),
            "tab" => {
                self.close_host_picker();
                return false;
            }
            "up" | "down" => {
                let end = self.choices(kind).len().saturating_sub(1);
                self.host_form.cursor = if key == "down" {
                    (self.host_form.cursor + 1).min(end)
                } else {
                    self.host_form.cursor.saturating_sub(1)
                };
                self.host_form
                    .choices_scroll
                    .scroll_to_item(self.host_form.cursor);
            }
            "enter" => {
                if let Some(row) = self.choices(kind).into_iter().nth(self.host_form.cursor) {
                    self.pick(row.choice);
                } else if !kind.separate_search() {
                    self.close_host_picker();
                }
            }
            _ => return false,
        }
        true
    }

    pub(in crate::app) fn picker_input(
        &self,
        field: gpui::Stateful<gpui::Div>,
        kind: Picker,
        id: &'static str,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let button: SharedString = match kind {
            Picker::Identity => "host-identities".into(),
            Picker::Gateway => "host-gateways".into(),
            Picker::Key => "host-keys".into(),
            Picker::Group => "host-groups".into(),
            Picker::Tags => "host-tags".into(),
            _ => format!("{id}-options").into(),
        };
        let identity = kind == Picker::Identity && self.host_form.selected.is_some();
        div()
            .relative()
            .w_full()
            .flex_shrink_0()
            .child(field.pr(px(if identity { 56. } else { 30. })))
            .when(identity, |s| {
                s.child(
                    div().absolute().right(px(30.)).top(px(5.)).child(
                        icon_button(
                            "credential-unselect",
                            Icon::Close,
                            "改为手动输入",
                            p,
                            cx.listener(|app, _, window, cx| {
                                cx.stop_propagation();
                                app.close_host_picker();
                                app.host_form.reset_choice();
                                app.focused_target = FocusedTarget::ProfilePassword;
                                app.sync_text_editor();
                                window.focus(&app.focus_handle, cx);
                                cx.notify();
                            }),
                        )
                        .size(px(24.)),
                    ),
                )
            })
            .child(self.host_form.anchors.marker(kind))
            .child(
                div()
                    .absolute()
                    .right(px(4.))
                    .top(px(5.))
                    .child(self.picker_arrow(kind, button, p, cx)),
            )
            .into_any_element()
    }

    pub(super) fn picker_arrow(
        &self,
        kind: Picker,
        id: SharedString,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active = self.host_form.picker == Some(kind);
        let text = match kind {
            Picker::Identity => "选择通用凭据",
            Picker::Gateway => "选择跳板机",
            Picker::Key => "选择私钥",
            Picker::Group => "选择分组",
            Picker::Tags => "多选标签",
            _ => "选择已有值",
        };
        control(id)
            .size(px(24.))
            .flex_shrink_0()
            .rounded(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .child(
                (if active { Icon::Up } else { Icon::Down })
                    .draw(14., if active { p.accent } else { p.text_secondary }),
            )
            .hover(move |s| s.bg(p.bg_elevated))
            .button_motion()
            .tooltip(hint(text, p))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |app, _, w, cx| {
                cx.stop_propagation();
                app.toggle_picker(kind, w, cx)
            }))
    }

    pub(super) fn host_dropdown(
        &self,
        kind: Picker,
        viewport: Size<Pixels>,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(bounds) = self.host_form.anchors.field(kind) else {
            return div().into_any_element();
        };
        let rich = kind.separate_search();
        let min_width = if rich {
            320.
        } else if matches!(kind, Picker::Value(FocusedTarget::ProfilePort)) {
            115.
        } else {
            188.
        };
        let width = bounds
            .size
            .width
            .max(px(min_width))
            .min(viewport.width - px(24.));
        let available = (viewport.height - bounds.bottom()).max(bounds.top()) - px(16.);
        let height = available
            .min(px(if rich { 295. } else { 224. }))
            .max(px(115.));
        let (icon, empty, create) = match kind {
            Picker::Gateway => (Icon::Server, "暂无可用的 SSH 主机", "新建跳板机"),
            Picker::Key => (Icon::Key, "暂无密钥", "新建密钥"),
            Picker::Identity => (Icon::Identity, "暂无通用凭据", "新建凭据"),
            Picker::Group => (Icon::Folder, "输入名称可新建分组", ""),
            Picker::Tags => (Icon::Tag, "输入标签，用逗号分隔", ""),
            Picker::Value(_) => (Icon::Check, "没有匹配项", ""),
        };
        let mut list = control("host-choices")
            .flex()
            .flex_col()
            .min_h(px(0.))
            .overflow_y_scroll()
            .gap(px(2.))
            .track_scroll(&self.host_form.choices_scroll);
        let rows = self.choices(kind);
        if rows.is_empty() {
            list = list.child(
                div()
                    .py(px(8.))
                    .px(px(8.))
                    .text_size(px(12.))
                    .text_color(p.text_muted)
                    .child(if self.host_form.search.trim().is_empty() {
                        empty
                    } else {
                        "没有匹配项"
                    }),
            );
        }
        for (i, row) in rows.into_iter().enumerate() {
            let is_cursor = i == self.host_form.cursor;
            let active = self.selected_choice(&row.choice);
            let mut label = div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(div().truncate().child(row.title.clone()));
            if rich {
                label = label.child(
                    div()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(p.text_secondary)
                        .child(row.detail.clone()),
                );
            }
            let new = row.id == "host-create-group-value" || row.id == "host-create-tag-value";
            list = list.child(
                control(row.id)
                    .h(px(if rich { 48. } else { 30. }))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .gap(px(7.))
                    .rounded(px(6.))
                    .button_motion()
                    .text_size(px(12.5))
                    .when(is_cursor, |s| s.bg(p.bg_surface_alt))
                    .when(active, |s| s.text_color(p.accent))
                    .hover(move |s| s.bg(p.accent_soft))
                    .when(!matches!(kind, Picker::Value(_)), |s| {
                        s.child((if new { Icon::Plus } else { icon }).draw(
                            15.,
                            if active || rich {
                                p.accent
                            } else {
                                p.text_muted
                            },
                        ))
                    })
                    .child(label)
                    .when(active, |s| s.child(Icon::Check.draw(14., p.accent)))
                    .tooltip(hint(if rich { row.detail } else { row.title }, p))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.pick(row.choice.clone());
                        cx.notify();
                        cx.stop_propagation();
                    })),
            );
        }

        let mut panel = control("host-picker-panel")
            .w(width)
            .max_h(height)
            .flex()
            .flex_col()
            .p(px(5.))
            .gap(px(4.))
            .occlude()
            .bg(p.bg_surface)
            .rounded(px(10.))
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down_out(cx.listener(move |app, e: &gpui::MouseDownEvent, _, cx| {
                if !bounds.contains(&e.position) && app.host_form.picker == Some(kind) {
                    app.close_host_picker();
                    cx.notify();
                }
            }));
        if rich {
            let placeholder = match kind {
                Picker::Key => "搜索密钥或路径",
                Picker::Identity => "搜索凭据或用户名",
                _ => "搜索名称或地址",
            };
            panel = panel.child(self.render_col_input_box(
                "host-picker-search",
                FocusedTarget::HostPickerSearch,
                &self.host_form.search,
                placeholder,
                p,
                cx,
            ));
        }
        if self.adding_metadata(kind) {
            let placeholder = if kind == Picker::Group {
                "分组名称"
            } else {
                "标签名称"
            };
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(self.render_row_input_box(
                        "host-new-value",
                        FocusedTarget::HostPickerSearch,
                        &self.host_form.search,
                        placeholder,
                        p,
                        cx,
                    ))
                    .child(icon_button(
                        "host-accept-value",
                        Icon::Check,
                        "确认",
                        p,
                        cx.listener(move |app, _, _, cx| {
                            app.accept_metadata(kind);
                            cx.notify();
                        }),
                    )),
            );
        } else {
            panel = panel.child(list);
            if matches!(kind, Picker::Group | Picker::Tags) && self.host_form.search.is_empty() {
                panel = panel.child(
                    control("host-new-meta")
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .h(px(30.))
                        .px(px(8.))
                        .flex_shrink_0()
                        .rounded(px(5.))
                        .text_color(p.accent)
                        .button_motion()
                        .text_size(px(12.5))
                        .hover(move |s| s.bg(p.accent_soft))
                        .child(Icon::Plus.draw(15., p.accent))
                        .child(if kind == Picker::Group {
                            "新建分组"
                        } else {
                            "添加标签"
                        })
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.host_form.search.clear();
                            app.focused_target = FocusedTarget::HostPickerSearch;
                            app.sync_text_editor();
                            cx.notify();
                        })),
                );
            }
        }
        if rich {
            panel = panel.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .pt(px(3.))
                    .child(
                        control("host-create-option")
                            .flex()
                            .gap(px(4.))
                            .items_center()
                            .px(px(7.))
                            .h(px(28.))
                            .text_size(px(12.))
                            .rounded(px(5.))
                            .button_motion()
                            .text_color(p.accent)
                            .hover(move |s| s.bg(p.accent_soft))
                            .child(Icon::Plus.draw(14., p.accent))
                            .child(create)
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.create_from_picker(kind);
                                cx.notify();
                            })),
                    )
                    .when(kind == Picker::Key, |s| {
                        s.child(
                            control("host-import-key")
                                .px(px(6.))
                                .text_size(px(12.))
                                .text_color(p.accent)
                                .button_motion()
                                .child("导入密钥")
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.create_from_picker(Picker::Key);
                                    app.host_form.key_text = Some(Default::default());
                                    cx.notify();
                                })),
                        )
                        .child(
                            control("host-browse-key")
                                .px(px(8.))
                                .text_size(px(12.))
                                .text_color(p.accent)
                                .button_motion()
                                .child("选择文件")
                                .on_click(cx.listener(|app, _, _, cx| app.choose_keys(true, cx))),
                        )
                    })
                    .when(kind == Picker::Gateway, |s| {
                        s.child(
                            control("host-no-gateway")
                                .px(px(8.))
                                .text_size(px(12.))
                                .text_color(p.text_secondary)
                                .button_motion()
                                .child("直连")
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.draft.jump_profile_id = None;
                                    app.draft.jump_host.clear();
                                    app.close_host_picker();
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }
        let right = bounds.left() + width > viewport.width - px(10.);
        let anchor = if right {
            Anchor::TopRight
        } else {
            Anchor::TopLeft
        };
        let corner = if right {
            Anchor::BottomRight
        } else {
            Anchor::BottomLeft
        };
        let lift = if bounds.bottom() + height > viewport.height {
            -1.
        } else {
            1.
        };
        anchored()
            .attach(bounds, corner)
            .anchor(anchor)
            .offset(point(px(0.), px(5.)))
            .snap_to_window_with_margin(px(7.))
            .child(self.present(panel, "connection-dropdown-in", -4. * lift, cx))
            .into_any_element()
    }
}

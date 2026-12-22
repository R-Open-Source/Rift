use super::*;

const TYPES: [(ForwardKind, &str, &str); 3] = [
    (
        ForwardKind::Local,
        "local",
        "在本机监听，通过 SSH 主机访问目标服务",
    ),
    (
        ForwardKind::Remote,
        "remote",
        "在 SSH 主机上监听，转发到本机可访问的服务",
    ),
    (
        ForwardKind::Dynamic,
        "dynamic",
        "在本机提供 SOCKS 4/5 代理，由 SSH 主机访问目标",
    ),
];
fn glyph(kind: ForwardKind) -> Icon {
    match kind {
        ForwardKind::Local => Icon::Swap,
        ForwardKind::Remote => Icon::Return,
        ForwardKind::Dynamic => Icon::Cloud,
    }
}
fn kind_color(kind: ForwardKind, p: ThemePalette) -> (gpui::Rgba, gpui::Rgba) {
    match kind {
        ForwardKind::Local => (p.accent, p.accent_soft),
        ForwardKind::Remote => (p.success, p.success_soft),
        ForwardKind::Dynamic => (p.warning, p.warning_soft),
    }
}
fn type_icon(kind: ForwardKind, p: ThemePalette) -> gpui::Div {
    let (fg, bg) = kind_color(kind, p);
    div()
        .size(px(36.))
        .flex_shrink_0()
        .rounded(px(9.))
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .child(glyph(kind).draw(19., fg))
}
fn heading(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(13.))
        .child(text.into())
}
fn warning(message: String, p: ThemePalette) -> gpui::Div {
    div()
        .flex_shrink_0()
        .px(px(12.))
        .py(px(8.))
        .text_size(px(12.))
        .bg(p.danger_soft)
        .text_color(p.danger)
        .rounded(px(7.))
        .child(message)
}

impl RtermxApp {
    pub(in crate::app) fn render_forwards(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(draft) = &self.management.draft {
            return self.forward_form(draft, width, p, cx);
        }
        let rules = &self.settings.settings().port_forwards;
        let compact = width < 680.;
        let padding = if compact { 14. } else { 24. };
        let hosts = self.gateways();
        let online = hosts.iter().filter(|h| h.session.is_some()).count();
        let mut page = div()
            .id("forward-page")
            .debug_selector(|| "forward-page".into())
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .h(px(57.))
                    .flex_shrink_0()
                    .px(px(padding))
                    .child(action_button(
                        "forward-new",
                        "＋  新建转发",
                        true,
                        p,
                        cx.listener(|app, _, _, cx| {
                            app.begin_forward(ForwardKind::Local, None, cx)
                        }),
                    ))
                    .child(div().flex_1())
                    .child(dot(if online > 0 { p.success } else { p.text_muted }))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.text_secondary)
                            .child(format!("{online} 个 SSH 会话在线")),
                    ),
            );
        let mut list = div()
            .id("forward-rules")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(padding))
            .pr(px(workspace::glass::TOOL_CLEARANCE));
        if !cfg!(unix) {
            list = list.child(warning("此平台的 OpenSSH 暂不支持会话复用".into(), p));
        }
        if let Some(error) = &self.management.error {
            list = list.child(warning(error.clone(), p));
        }
        if rules.is_empty() {
            list = list.child(heading("选择转发类型"));
            for (kind, id, caption) in TYPES {
                list = list.child(
                    div()
                        .id(SharedString::from(format!("create-{id}")))
                        .debug_selector(move || format!("create-{id}"))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(13.))
                        .p(px(14.))
                        .rounded(px(10.))
                        .button_motion()
                        .bg(p.bg_surface)
                        .hover(move |s| s.bg(p.bg_surface_alt))
                        .child(type_icon(kind, p))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .child(heading(kind.label()))
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(p.text_secondary)
                                        .child(caption),
                                ),
                        )
                        .child(Icon::Chevron.draw(16., p.text_muted))
                        .on_click(
                            cx.listener(move |app, _, _, cx| app.begin_forward(kind, None, cx)),
                        ),
                );
            }
            if hosts.is_empty() {
                list = list.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(12.))
                        .pt(px(8.))
                        .child(action_button(
                            "forward-add-host",
                            "添加 SSH 主机",
                            false,
                            p,
                            cx.listener(|app, _, _, cx| {
                                app.open_new_profile_modal(Some(ProtocolKind::Ssh));
                                cx.notify();
                            }),
                        ))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(p.text_secondary)
                                .child("也可在新建会话中登录 SSH"),
                        ),
                );
            }
        } else {
            list = list.child(heading(format!("转发规则   {}", rules.len())));
            for rule in rules {
                let id = rule.id;
                let host = hosts.iter().find(|h| h.matches(rule));
                let active = self.forwarding_active(id);
                let busy = self.management.busy.contains(&id);
                let waiting = self.management.waiting.contains_key(&id);
                let locked = self.management.locked(id);
                let deleting = self.management.deleting == Some(id);
                let (text, color) = if busy {
                    ("处理中", p.text_muted)
                } else if waiting {
                    ("等待登录", p.warning)
                } else if active {
                    ("运行中", p.success)
                } else if host.is_none() {
                    ("需选择主机", p.warning)
                } else {
                    ("已停止", p.text_muted)
                };
                let mut controls = div().flex().flex_shrink_0().items_center().gap(px(6.));
                if deleting {
                    controls = controls
                        .child(action_button(
                            format!("forward-keep-{id}"),
                            "取消",
                            false,
                            p,
                            cx.listener(|app, _, _, cx| {
                                app.management.deleting = None;
                                cx.notify();
                            }),
                        ))
                        .child(action_button(
                            format!("forward-delete-confirm-{id}"),
                            "确认删除",
                            true,
                            ThemePalette {
                                accent: p.danger,
                                ..p
                            },
                            cx.listener(move |app, _, _, cx| app.delete_forward(id, cx)),
                        ));
                } else {
                    if !locked {
                        let edit = rule.clone();
                        controls = controls
                            .child(icon_button(
                                format!("forward-edit-{id}"),
                                Icon::Edit,
                                "编辑规则",
                                p,
                                cx.listener(move |app, _, _, cx| {
                                    app.begin_forward(edit.kind, Some(&edit), cx)
                                }),
                            ))
                            .child(icon_button(
                                format!("forward-delete-{id}"),
                                Icon::Trash,
                                "删除规则",
                                p,
                                cx.listener(move |app, _, _, cx| app.delete_forward(id, cx)),
                            ));
                    }
                    if !busy && (locked || host.is_some()) {
                        let toggle = rule.clone();
                        let caption = if waiting {
                            "取消"
                        } else if active {
                            "停止"
                        } else if host.is_some_and(|h| h.session.is_some()) {
                            "启动"
                        } else {
                            "连接并启动"
                        };
                        let fg = if active { p.danger } else { p.accent };
                        controls = controls.child(
                            div()
                                .id(SharedString::from(format!("forward-toggle-{id}")))
                                .debug_selector(move || format!("forward-toggle-{id}"))
                                .h(px(31.))
                                .px(px(11.))
                                .rounded(px(7.))
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .bg(if active { p.danger_soft } else { p.accent_soft })
                                .text_color(fg)
                                .text_size(px(12.))
                                .button_motion()
                                .hover(move |s| s.opacity(0.85))
                                .child(
                                    if active || waiting {
                                        Icon::Stop
                                    } else {
                                        Icon::Play
                                    }
                                    .draw(14., fg),
                                )
                                .child(caption)
                                .on_click(cx.listener(move |app, _, _, cx| {
                                    app.toggle_forward(toggle.clone(), cx)
                                })),
                        );
                    }
                }
                let endpoint = rule.ssh_endpoint.trim_start_matches("ssh://").to_string();
                let route = format!("{}  →  {}", rule.listener(), rule.target());
                let title = div()
                    .when(compact, |s| s.flex_1())
                    .when(!compact, |s| {
                        s.w(px((width * 0.34).min(420.))).flex_shrink_0()
                    })
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(heading(rule.name.clone()).min_w(px(0.)).truncate())
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(11.))
                                    .text_color(color)
                                    .child(text),
                            ),
                    )
                    .child(
                        div()
                            .text_color(p.text_secondary)
                            .text_size(px(12.))
                            .truncate()
                            .child(format!("{}  ·  {endpoint}", rule.kind.label())),
                    );
                let addr = div()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(!compact, |s| s.flex_1())
                    .child(div().truncate().text_size(px(12.5)).child(route))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(if !rule.is_loopback() {
                                p.warning
                            } else {
                                p.text_muted
                            })
                            .child(if !rule.is_loopback() {
                                "非回环监听"
                            } else if rule.kind == ForwardKind::Remote {
                                "远程监听"
                            } else {
                                "本机监听"
                            }),
                    );
                let mut addr = Some(addr);
                list = list.child(
                    div()
                        .id(SharedString::from(format!("forward-rule-{id}")))
                        .debug_selector(move || format!("forward-rule-{id}"))
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .p(px(14.))
                        .rounded(px(10.))
                        .bg(p.bg_surface)
                        .gap(px(10.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(12.))
                                .child(type_icon(rule.kind, p))
                                .child(title)
                                .when(!compact, |s| s.child(addr.take().unwrap()))
                                .child(controls),
                        )
                        .when(compact, |s| s.child(addr.take().unwrap())),
                );
            }
        }
        page = page.child(list);
        page.into_any_element()
    }

    fn forward_form(
        &self,
        d: &Draft,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pad = if width < 640. { 14. } else { 24. };
        let mut modes = div()
            .flex()
            .flex_shrink_0()
            .h(px(40.))
            .gap(px(3.))
            .p(px(3.))
            .rounded(px(8.))
            .bg(p.bg_surface);
        for (kind, id, _) in TYPES {
            let active = d.kind == kind;
            let color = if active { p.accent } else { p.text_secondary };
            modes = modes.child(
                div()
                    .id(SharedString::from(format!("forward-kind-{id}")))
                    .debug_selector(move || format!("forward-kind-{id}"))
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(7.))
                    .rounded(px(6.))
                    .text_color(color)
                    .text_size(px(12.))
                    .button_motion()
                    .when(active, |s| s.bg(p.accent_soft))
                    .when(!active, |s| s.hover(move |s| s.bg(p.bg_surface_alt)))
                    .child(glyph(kind).draw(16., color))
                    .child(kind.label())
                    .on_click(cx.listener(move |app, _, _, cx| {
                        if let Some(d) = &mut app.management.draft {
                            d.kind = kind;
                            d.choosing = false;
                            if kind == ForwardKind::Dynamic
                                && matches!(
                                    app.focused_target,
                                    FocusedTarget::TargetHost | FocusedTarget::TargetPort
                                )
                            {
                                app.focused_target = FocusedTarget::BindPort;
                            }
                        }
                        app.management.error = None;
                        cx.notify();
                    })),
            );
        }
        let caption = TYPES.iter().find(|t| t.0 == d.kind).unwrap().2;
        let hosts = self.gateways();
        let selected = d.gateway.as_ref();
        let label = |g: &Gateway| {
            format!(
                "{}   ·   {}",
                g.profile.name,
                g.profile.endpoint_summary().trim_start_matches("ssh://")
            )
        };
        let mut chooser = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(5.))
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child("SSH 主机"),
            )
            .child(
                div()
                    .id("forward-gateway")
                    .debug_selector(|| "forward-gateway".into())
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(9.))
                    .h(px(36.))
                    .px(px(11.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if d.choosing { p.border_focus } else { p.border })
                    .bg(p.bg_input)
                    .button_motion()
                    .child(dot(if selected.is_some_and(|h| h.session.is_some()) {
                        p.success
                    } else {
                        p.text_muted
                    }))
                    .child(
                        div().flex_1().min_w(px(0.)).truncate().child(
                            selected
                                .map(label)
                                .unwrap_or_else(|| "选择已保存或已登录的主机".into()),
                        ),
                    )
                    .child(Icon::Down.draw(15., p.text_secondary))
                    .on_click(cx.listener(|app, _, _, cx| {
                        if let Some(d) = &mut app.management.draft {
                            d.choosing = !d.choosing;
                        }
                        cx.notify();
                    })),
            );
        if d.choosing || hosts.is_empty() {
            let mut choices = div()
                .id("forward-host-list")
                .flex()
                .flex_col()
                .flex_shrink_0()
                .max_h(px(152.))
                .overflow_y_scroll()
                .p(px(5.))
                .rounded(px(7.))
                .bg(p.bg_surface_alt);
            for (i, host) in hosts.into_iter().enumerate() {
                choices = choices.child(
                    div()
                        .id(SharedString::from(format!("forward-host-{i}")))
                        .debug_selector(move || format!("forward-host-{i}"))
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .flex_shrink_0()
                        .h(px(34.))
                        .px(px(8.))
                        .button_motion()
                        .rounded(px(5.))
                        .hover(move |s| s.bg(p.bg_elevated))
                        .child(dot(if host.session.is_some() {
                            p.success
                        } else {
                            p.text_muted
                        }))
                        .child(div().flex_1().min_w(px(0.)).truncate().child(label(&host)))
                        .child(
                            div().text_color(p.text_muted).text_xs().child(
                                host.session
                                    .map(|id| format!("会话 {id}"))
                                    .unwrap_or_else(|| "已保存".into()),
                            ),
                        )
                        .on_click(cx.listener(move |app, _, _, cx| {
                            if let Some(d) = &mut app.management.draft {
                                d.gateway = Some(host.clone());
                                d.choosing = false;
                            }
                            app.management.error = None;
                            cx.notify();
                        })),
                );
            }
            chooser = chooser.child(choices.child(action_button(
                "forward-create-host",
                "＋  添加 SSH 主机",
                false,
                p,
                cx.listener(|app, _, _, cx| {
                    app.open_new_profile_modal(Some(ProtocolKind::Ssh));
                    cx.notify();
                }),
            )));
        }
        let mut form = div()
            .w_full()
            .max_w(px(612.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(modes)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(p.text_secondary)
                    .child(caption),
            )
            .child(self.render_col_input_box(
                "forward-name",
                FocusedTarget::ForwardName,
                &d.name,
                "可选，例如开发数据库",
                p,
                cx,
            ))
            .child(chooser)
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .flex_shrink_0()
                    .child(self.render_row_input_box(
                        "forward-bind-host",
                        FocusedTarget::BindHost,
                        &d.bind_host,
                        "127.0.0.1",
                        p,
                        cx,
                    ))
                    .child(
                        div()
                            .w(px(136.))
                            .flex_shrink_0()
                            .child(self.render_col_input_box(
                                "forward-bind-port",
                                FocusedTarget::BindPort,
                                &d.bind_port,
                                if d.kind == ForwardKind::Dynamic {
                                    "1080"
                                } else {
                                    "15432"
                                },
                                p,
                                cx,
                            )),
                    ),
            );
        if d.kind != ForwardKind::Dynamic {
            form = form.child(
                div()
                    .flex()
                    .gap(px(12.))
                    .flex_shrink_0()
                    .child(self.render_row_input_box(
                        "forward-target-host",
                        FocusedTarget::TargetHost,
                        &d.target_host,
                        "主机名或 IP 地址",
                        p,
                        cx,
                    ))
                    .child(
                        div()
                            .w(px(136.))
                            .flex_shrink_0()
                            .child(self.render_col_input_box(
                                "forward-target-port",
                                FocusedTarget::TargetPort,
                                &d.target_port,
                                "5432",
                                p,
                                cx,
                            )),
                    ),
            );
        }
        let external = d.bind_host.trim() != "localhost"
            && d.bind_host
                .trim()
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| !ip.is_loopback());
        if external {
            form = form.child(div().text_size(px(12.)).text_color(p.warning).child(
                if d.kind == ForwardKind::Dynamic {
                    "非回环地址可能让其他设备使用这个无密码 SOCKS 代理。"
                } else {
                    "非回环地址可能让其他设备访问此服务。"
                },
            ));
        }
        let mut footer = div()
            .w_full()
            .max_w(px(612. + pad + workspace::glass::TOOL_CLEARANCE))
            .flex()
            .flex_shrink_0()
            .flex_col()
            .gap(px(8.))
            .pl(px(pad))
            .pr(px(workspace::glass::TOOL_CLEARANCE))
            .py(px(12.))
            .border_t_1()
            .border_color(p.border);
        if let Some(e) = &self.management.error {
            footer = footer.child(warning(e.clone(), p));
        }
        let can_start = cfg!(unix) && selected.is_some_and(|g| g.session.is_some());
        let mut buttons = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .justify_end()
            .child(action_button(
                "forward-cancel",
                "取消",
                false,
                p,
                cx.listener(|app, _, _, cx| {
                    app.management.draft = None;
                    app.management.error = None;
                    app.focused_target = FocusedTarget::None;
                    cx.notify();
                }),
            ))
            .child(action_button(
                "forward-save",
                "保存",
                !can_start,
                p,
                cx.listener(|app, _, _, cx| app.save_forward(false, cx)),
            ));
        if can_start {
            buttons = buttons.child(action_button(
                "forward-save-start",
                "保存并启动",
                true,
                p,
                cx.listener(|app, _, _, cx| app.save_forward(true, cx)),
            ));
        }
        div()
            .id("forward-form")
            .debug_selector(|| "forward-form".into())
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .h(px(50.))
                    .px(px(pad))
                    .child(heading(if d.id.is_some() {
                        "编辑规则"
                    } else {
                        "新建转发"
                    })),
            )
            .child(
                div()
                    .id("forward-form-scroll")
                    .min_h(px(0.))
                    .flex_shrink(1.)
                    .p(px(pad))
                    .pr(px(workspace::glass::TOOL_CLEARANCE))
                    .overflow_y_scroll()
                    .child(self.present(form, "forward-form-in", 8., cx)),
            )
            .child(footer.child(buttons))
            .into_any_element()
    }
}

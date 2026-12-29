use super::*;
use gpui::{FontWeight, StatefulInteractiveElement};

pub(in crate::app) fn key(id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div().id(id.clone()).debug_selector(move || id.to_string())
}
pub(in crate::app) fn row() -> gpui::Div {
    div().flex().items_center().gap(px(10.)).min_w(px(0.))
}
pub(in crate::app) fn col() -> gpui::Div {
    div().flex().flex_col().min_w(px(0.))
}
pub(in crate::app) fn panel(p: ThemePalette) -> gpui::Div {
    col()
        .w_full()
        .flex_shrink_0()
        .px(px(15.))
        .py(px(13.))
        .gap(px(11.))
        .bg(p.bg_surface.opacity(0.82))
        .border_1()
        .border_color(p.border.opacity(0.72))
        .rounded(px(12.))
}
pub(in crate::app) fn title(text: impl Into<SharedString>, p: ThemePalette) -> gpui::Div {
    div()
        .min_w(px(0.))
        .truncate()
        .text_size(px(13.))
        .text_color(p.text_primary)
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}
pub(in crate::app) fn info(text: impl Into<SharedString>, p: ThemePalette) -> gpui::Div {
    div()
        .min_w(px(0.))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(p.text_secondary)
        .child(text.into())
}
pub(in crate::app) fn symbol(icon: Icon, p: ThemePalette) -> gpui::Div {
    div()
        .flex_shrink_0()
        .size(px(34.))
        .rounded(px(10.))
        .bg(p.accent_soft.opacity(0.67))
        .flex()
        .items_center()
        .justify_center()
        .child(icon.draw(18., p.accent))
}
fn option(
    id: impl Into<SharedString>,
    label: &'static str,
    on: bool,
    p: ThemePalette,
) -> gpui::Stateful<gpui::Div> {
    key(id)
        .h(px(27.))
        .flex_shrink_0()
        .rounded(px(6.))
        .px(px(9.))
        .flex()
        .items_center()
        .whitespace_nowrap()
        .text_size(px(12.))
        .button_motion()
        .text_color(if on { p.accent } else { p.text_secondary })
        .when(on, |s| s.bg(p.accent_soft))
        .when(!on, |s| s.hover(move |s| s.bg(p.bg_elevated)))
        .child(label)
}

impl RiftApp {
    pub(in crate::app) fn devices_connected(&self) -> bool {
        self.devices.link.is_some()
    }

    pub(in crate::app) fn device_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event.keystroke.key.as_str() {
            "escape" => {
                if self.devices.confirm.take().is_none() {
                    self.enter_library(false);
                    window.focus(&self.focus_handle, cx);
                }
            }
            "tab"
                if !self.settings.settings().device_paired
                    && !self.devices_connected()
                    && self.devices.unsaved.is_none() =>
            {
                self.set_focused_target(if self.focused_target == FocusedTarget::DeviceName {
                    FocusedTarget::PairCode
                } else {
                    FocusedTarget::DeviceName
                });
                self.sync_text_editor();
            }
            "enter"
                if matches!(
                    self.focused_target,
                    FocusedTarget::DeviceName | FocusedTarget::PairCode
                ) =>
            {
                self.pair_device(cx)
            }
            "enter" | "up" | "down" => {}
            _ => return false,
        }
        true
    }

    pub(in crate::app) fn render_devices(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let compact = width < 590.;
        let pad = if compact { 14. } else { 26. };
        let mut body = col()
            .w_full()
            .max_w(px(if self.devices.link.is_some() {
                960.
            } else {
                512.
            }))
            .flex_shrink_0()
            .gap(px(15.))
            .text_color(p.text_primary)
            .text_size(px(13.));
        if let Some(link) = self.devices.link.as_ref() {
            let directory = link.directory();
            let device = link.device();
            let status = if directory.connected {
                "已连接"
            } else if directory.error.is_some() {
                "重连中"
            } else {
                "连接中"
            };
            let mut header = row()
                .w_full()
                .flex_wrap()
                .child(symbol(Icon::Devices, p))
                .child(
                    col()
                        .min_w(px(100.))
                        .flex_1()
                        .gap(px(3.))
                        .child(
                            row()
                                .child(title(device.name.clone(), p))
                                .child(dot(if directory.connected {
                                    p.success
                                } else {
                                    p.warning
                                }))
                                .child(info(status, p)),
                        )
                        .child(
                            info(
                                format!(
                                    "{} · {}",
                                    if device.owner { "主设备" } else { "本机" },
                                    device.server.url
                                ),
                                p,
                            )
                            .truncate(),
                        ),
                )
                .child(icon_button(
                    "device-refresh",
                    Icon::Restart,
                    "刷新在线设备",
                    p,
                    cx.listener(|app, _, _, cx| {
                        if let Some(l) = &app.devices.link {
                            l.refresh()
                        }
                        cx.notify()
                    }),
                ));
            if device.owner && directory.connected {
                header = header.child(action_button(
                    "device-invite",
                    "复制配对码",
                    true,
                    p,
                    cx.listener(|app, _, _, cx| app.invite_device(cx)),
                ));
            }
            if self.devices.unsaved.is_some() {
                header = header.child(action_button(
                    "device-save",
                    "重试保存",
                    false,
                    p,
                    cx.listener(|app, _, _, cx| app.retry_device_save(cx)),
                ));
            } else {
                header = header.child(
                    option("device-pause", "暂停连接", false, p).when(!self.devices.busy, |s| {
                        s.on_click(cx.listener(|app, _, _, cx| app.disconnect_device(cx)))
                    }),
                );
            }
            body = body.child(header);
            if let Some(error) = directory.error {
                body = body.child(info(error, p).text_color(p.warning));
            }
            body = body.child(self.device_feedback(p));
            body = body.child(row().mt(px(5.)).child(title("其他设备", p)).child(info(
                format!(
                    "{} 台在线",
                    directory.peers.iter().filter(|p| p.online).count()
                ),
                p,
            )));
            if directory.peers.is_empty() {
                body = body.child(panel(p).child(info(
                    if device.owner {
                        "复制配对码，在另一台 Rift 的「连接中心 → 远程设备」中粘贴。"
                    } else {
                        "暂无其他设备在线"
                    },
                    p,
                )));
            }
            for peer in directory.peers {
                let id = peer.id;
                let mut card = panel(p);
                let mut head = row()
                    .child(Icon::Devices.draw(17., p.text_secondary))
                    .child(title(peer.name, p))
                    .child(
                        info(if peer.online { "在线" } else { "离线" }, p)
                            .text_color(if peer.online { p.success } else { p.text_muted }),
                    )
                    .child(div().flex_1());
                if device.owner {
                    head = head.child(icon_button(
                        format!("remove-{id}"),
                        Icon::Trash,
                        "移除这台设备",
                        p,
                        cx.listener(move |app, _, _, cx| {
                            app.devices.confirm = Some(Confirm::Remove(id));
                            cx.notify()
                        }),
                    ));
                }
                card = card.child(head);
                if matches!(self.devices.confirm, Some(Confirm::Remove(target)) if target == id) {
                    card = card.child(self.device_confirm(Confirm::Remove(id), p, cx));
                }
                if peer.online && peer.sessions.is_empty() {
                    card = card.child(info("暂未共享终端", p));
                }
                for session in peer.sessions {
                    let sid = session.id;
                    card = card.child(
                        key(format!("attach-{sid}"))
                            .h(px(39.))
                            .flex()
                            .min_w(px(0.))
                            .items_center()
                            .gap(px(10.))
                            .px(px(10.))
                            .rounded(px(8.))
                            .bg(p.bg_window.opacity(0.48))
                            .button_motion()
                            .hover(move |s| s.bg(p.bg_surface_alt))
                            .child(Icon::Terminal.draw(16., p.accent))
                            .child(div().flex_1().min_w(px(0.)).truncate().child(session.title))
                            .child(
                                info(
                                    if session.writable {
                                        "可输入"
                                    } else {
                                        "只读"
                                    },
                                    p,
                                )
                                .flex_shrink_0(),
                            )
                            .child(Icon::Chevron.draw(14., p.text_muted))
                            .on_click(cx.listener(move |app, _, window, cx| {
                                app.attach_remote(id, &sid, window, cx)
                            })),
                    );
                }
                body = body.child(card);
            }
            body = body.child(title("本机终端", p).mt(px(6.)));
            let mut sessions = panel(p);
            let mut any = false;
            for tab in &self.tabs {
                let TabKind::LocalTerminal { session, .. } = &tab.kind else {
                    continue;
                };
                if session.remote().is_some()
                    || !session.is_alive()
                    || (tab.protocol() == ProtocolKind::Ssh && tab.ssh_session().is_none())
                {
                    continue;
                }
                any = true;
                let id = tab.id;
                let share = session.share();
                let current = share.map(|s| s.info().writable);
                let mut choices = row()
                    .gap(px(2.))
                    .bg(p.bg_window.opacity(0.63))
                    .rounded(px(8.))
                    .p(px(2.))
                    .flex_shrink_0();
                for (level, label, tag) in [
                    (None, "关闭", "off"),
                    (Some(false), "只读", "read"),
                    (Some(true), "可输入", "write"),
                ] {
                    choices = choices.child(
                        option(format!("share-{tag}-{id}"), label, current == level, p).on_click(
                            cx.listener(move |app, _, _, cx| {
                                if current == level {
                                    return;
                                }
                                if level == Some(true) {
                                    app.devices.confirm = Some(Confirm::Allow(id));
                                    cx.notify();
                                } else {
                                    app.set_share(id, level, cx)
                                }
                            }),
                        ),
                    );
                }
                sessions = sessions.child(
                    row()
                        .flex_wrap()
                        .child(
                            row()
                                .flex_1()
                                .min_w(px(100.))
                                .child(Icon::protocol(tab.protocol()).draw(16., p.text_secondary))
                                .child(div().min_w(px(0.)).truncate().child(tab.display_title()))
                                .when_some(share, |s, share| {
                                    s.child(
                                        info(format!("{} 人接入", share.viewers()), p)
                                            .flex_shrink_0(),
                                    )
                                }),
                        )
                        .child(choices),
                );
                if matches!(self.devices.confirm, Some(Confirm::Allow(target)) if target == id) {
                    sessions = sessions.child(self.device_confirm(Confirm::Allow(id), p, cx));
                }
            }
            if !any {
                sessions = sessions.child(info(
                    "打开本机终端或已登录的 SSH 会话后，可以在这里选择共享权限。",
                    p,
                ));
            }
            body = body.child(sessions);
            let auto = self.settings.settings().sync_connections;
            let mut sync = panel(p)
                .child(
                    row()
                        .flex_wrap()
                        .child(symbol(Icon::Cloud, p))
                        .child(
                            col()
                                .flex_1()
                                .min_w(px(96.))
                                .gap(px(4.))
                                .child(title("连接库同步", p))
                                .child(info(format!("云端版本 {}", directory.revision), p)),
                        )
                        .child(
                            option(
                                "device-auto-sync",
                                if auto {
                                    "自动同步已开"
                                } else {
                                    "自动同步"
                                },
                                auto,
                                p,
                            )
                            .on_click(cx.listener(|app, _, _, cx| app.toggle_sync(cx))),
                        )
                        .child(action_button(
                            "device-sync",
                            "立即同步",
                            false,
                            p,
                            cx.listener(|app, _, _, cx| app.sync_devices(None, cx)),
                        )),
                )
                .child(info(
                    "仅同步远程连接、分组和标签。登录凭据、私钥和本机命令留在这台电脑。",
                    p,
                ));
            if let Some(review) = &self.devices.review {
                let names = review
                    .names
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("、");
                sync = sync
                    .child(
                        info(
                            format!(
                                "{} 项需确认，其中 {} 项涉及删除。{}。选择仅影响这些项目。",
                                review.names.len(),
                                review.deletions,
                                names
                            ),
                            p,
                        )
                        .text_color(p.warning),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .child(action_button(
                                "sync-local",
                                "保留本机",
                                false,
                                p,
                                cx.listener(|app, _, _, cx| {
                                    app.sync_devices(Some(Prefer::Local), cx)
                                }),
                            ))
                            .child(action_button(
                                "sync-cloud",
                                "采用云端",
                                false,
                                p,
                                cx.listener(|app, _, _, cx| {
                                    app.sync_devices(Some(Prefer::Cloud), cx)
                                }),
                            )),
                    );
            }
            body = body.child(sync);
            if !device.owner {
                body = body.child(
                    row().child(
                        option("device-forget", "解除配对", false, p)
                            .text_color(p.danger)
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.devices.confirm = Some(Confirm::Forget);
                                cx.notify()
                            })),
                    ),
                );
            }
            if matches!(self.devices.confirm, Some(Confirm::Forget)) {
                body = body.child(self.device_confirm(Confirm::Forget, p, cx));
            }
        } else if self.settings.settings().device_paired || self.devices.unsaved.is_some() {
            body = body.child(
                panel(p)
                    .child(
                        row()
                            .child(symbol(Icon::Devices, p))
                            .child(title("RiftServer", p)),
                    )
                    .child(self.device_feedback(p))
                    .when(!self.devices.busy, |s| {
                        s.child(action_button(
                            "device-resume",
                            "重新连接",
                            true,
                            p,
                            cx.listener(|app, _, _, cx| app.restore_device(cx)),
                        ))
                    }),
            );
        } else {
            let valid = Invite::parse(&self.devices.code).ok();
            let mut form = panel(p)
                .p(px(if compact { 16. } else { 24. }))
                .gap(px(15.))
                .child(
                    row()
                        .child(symbol(Icon::Devices, p))
                        .child(title("配对这台电脑", p).text_size(px(17.))),
                )
                .child(info(
                    "在主设备复制配对码。首次连接自建服务时，使用 RiftServer 生成的配对码。",
                    p,
                ))
                .child(col().gap(px(6.)).child(info("设备名称", p)).child(
                    self.render_col_input_box(
                        "device-name",
                        FocusedTarget::DeviceName,
                        &self.devices.name,
                        "这台电脑的名称",
                        p,
                        cx,
                    ),
                ))
                .child(
                    col().gap(px(6.)).child(info("配对码", p)).child(
                        row()
                            .child(self.render_row_input_box(
                                "pair-code",
                                FocusedTarget::PairCode,
                                &self.devices.code,
                                "粘贴一次性配对码",
                                p,
                                cx,
                            ))
                            .child(icon_button(
                                "paste-code",
                                Icon::Paste,
                                "从剪贴板粘贴",
                                p,
                                cx.listener(|app, _, _, cx| {
                                    if let Some(text) =
                                        cx.read_from_clipboard().and_then(|c| c.text())
                                    {
                                        app.devices.code = Zeroizing::new(
                                            text.trim().chars().take(4096).collect(),
                                        );
                                        app.set_focused_target(FocusedTarget::PairCode);
                                        app.sync_text_editor();
                                    }
                                    cx.notify()
                                }),
                            )),
                    ),
                );
            if let Some(invite) = valid {
                form = form.child(
                    info(
                        format!(
                            "{}  ·  {}",
                            invite.server.url,
                            &invite.server.id.to_string()[..12]
                        ),
                        p,
                    )
                    .truncate(),
                );
            }
            form = form.child(self.device_feedback(p)).child(
                row()
                    .child(info("配对后由你选择要共享的终端。", p).flex_1())
                    .child(action_button(
                        "device-pair",
                        "确认配对",
                        true,
                        p,
                        cx.listener(|app, _, _, cx| app.pair_device(cx)),
                    )),
            );
            body = body.child(form);
        }

        key("devices-page")
            .flex()
            .flex_col()
            .items_center()
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .overflow_y_scroll()
            .pl(px(pad))
            .pr(px(if compact { pad } else { 56. }))
            .pt(px(if self.devices.link.is_none() && !compact {
                56.
            } else {
                18.
            }))
            .pb(px(30.))
            .child(body)
            .into_any_element()
    }

    fn device_feedback(&self, p: ThemePalette) -> gpui::Div {
        let mut result = col().gap(px(6.)).flex_shrink_0();
        if !self.devices.note.is_empty() {
            result = result.child(info(self.devices.note.clone(), p).text_color(
                if self.devices.failed {
                    p.warning
                } else {
                    p.text_secondary
                },
            ));
        }
        result
    }

    fn device_confirm(
        &self,
        confirm: Confirm,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (message, label) = match confirm {
            Confirm::Allow(id) => {
                let name = self
                    .tabs
                    .iter()
                    .find(|t| t.id == id)
                    .map(WorkspaceTab::display_title)
                    .unwrap_or_default();
                (
                    format!("已配对的设备将能在「{name}」中输入并执行命令。"),
                    "允许输入",
                )
            }
            Confirm::Remove(id) => {
                let name = self
                    .devices
                    .link
                    .as_ref()
                    .and_then(|l| l.directory().peers.into_iter().find(|p| p.id == id))
                    .map(|p| p.name)
                    .unwrap_or_default();
                (format!("移除「{name}」并断开它的远程终端？"), "移除")
            }
            Confirm::Forget => ("移除这台电脑的设备密钥并停止共享。".to_owned(), "解除配对"),
        };
        row()
            .flex_wrap()
            .bg(p.warning_soft)
            .p(px(10.))
            .rounded(px(9.))
            .child(
                info(message, p)
                    .text_color(p.warning)
                    .flex_1()
                    .min_w(px(128.)),
            )
            .child(
                option("device-cancel", "取消", false, p).on_click(cx.listener(|app, _, _, cx| {
                    app.devices.confirm = None;
                    cx.notify()
                })),
            )
            .child(action_button(
                "device-confirm",
                label,
                false,
                p,
                cx.listener(|app, _, _, cx| app.confirm_device_action(cx)),
            ))
    }
}

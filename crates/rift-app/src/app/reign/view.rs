use super::*;
use crate::app::cloud::view::{col, info, key, panel, row, symbol, title};

impl RiftApp {
    pub(in crate::app) fn render_reign(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let compact = width < 590.;
        let state = &self.reign;
        let mut body = col().w_full().max_w(px(636.)).gap(px(14.)).flex_shrink_0();
        if let Some(user) = &state.login {
            let fp = user.fingerprint();
            let mut header = row().flex_wrap().child(symbol(Icon::Identity, p)).child(
                col()
                    .flex_1()
                    .gap(px(2.))
                    .child(title(user.name().to_string(), p).text_size(px(16.)))
                    .child(info(user.issuer().to_string(), p).truncate()),
            );
            if !state.busy() {
                header = header.child(action_button(
                    "reign-logout",
                    "退出登录",
                    false,
                    p,
                    cx.listener(|app, _, _, cx| app.run_reign(Action::Logout, cx)),
                ));
            }
            body = body.child(header);
            if let Some(directory) = &state.directory {
                let owner = directory.devices.iter().any(|d| d.this_device && d.owner);
                let mut sync =
                    panel(p).child(
                        row()
                            .flex_wrap()
                            .child(symbol(Icon::Cloud, p))
                            .child(col().flex_1().gap(px(3.)).child(title("连接库", p)).child(
                                info(format!("端到端加密 · 版本 {}", directory.revision), p),
                            ))
                            .when(
                                !state.busy() && state.confirm.is_none() && state.review.is_none(),
                                |s| {
                                    s.child(action_button(
                                        "reign-sync",
                                        "立即同步",
                                        true,
                                        p,
                                        cx.listener(|app, _, _, cx| {
                                            if !app.reign.reviewed {
                                                app.reign.confirm = Some(Confirm::Merge);
                                                cx.notify();
                                            } else {
                                                app.run_reign(Action::Sync(None), cx)
                                            }
                                        }),
                                    ))
                                },
                            ),
                    );
                if let Some(review) = &state.review {
                    let count = review.names.len();
                    let names = review
                        .names
                        .iter()
                        .take(4)
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join("、");
                    sync = sync
                        .child(title(
                            format!("{count} 项待确认，其中 {} 项涉及删除", review.deletions),
                            p,
                        ))
                        .child(info(names, p))
                        .child(
                            row()
                                .flex_wrap()
                                .child(action_button(
                                    "reign-sync-cancel",
                                    "取消",
                                    false,
                                    p,
                                    cx.listener(|app, _, _, cx| {
                                        app.reign.review = None;
                                        cx.notify()
                                    }),
                                ))
                                .child(action_button(
                                    "reign-sync-local",
                                    "保留本机",
                                    false,
                                    p,
                                    cx.listener(|app, _, _, cx| {
                                        app.run_reign(Action::Sync(Some(Prefer::Local)), cx)
                                    }),
                                ))
                                .child(action_button(
                                    "reign-sync-cloud",
                                    "使用云端",
                                    false,
                                    p,
                                    cx.listener(|app, _, _, cx| {
                                        app.run_reign(Action::Sync(Some(Prefer::Cloud)), cx)
                                    }),
                                )),
                        );
                } else {
                    sync = sync.child(info(
                        "手动合并连接和分组。密码、私钥和本机命令留在设备上。",
                        p,
                    ));
                }
                body = body.child(sync);
                if let Some(confirm) = state.confirm {
                    let (question, button) = match confirm {
                        Confirm::Merge => (
                            format!("将本机连接与「{}」的个人空间合并？", user.name()),
                            "确认同步",
                        ),
                        Confirm::Remove(id) => (
                            format!(
                                "移除「{}」？该设备将无法继续同步。",
                                directory
                                    .devices
                                    .iter()
                                    .find(|i| i.id == id)
                                    .map_or("此设备", |v| v.name.as_str())
                            ),
                            "移除",
                        ),
                        Confirm::Leave => (
                            "退出此账号的设备同步？已保存的连接会保留。".into(),
                            "退出同步",
                        ),
                    };
                    body = body.child(
                        panel(p).child(info(question, p)).child(
                            row()
                                .flex_wrap()
                                .child(action_button(
                                    "reign-confirm-cancel",
                                    "取消",
                                    false,
                                    p,
                                    cx.listener(|app, _, _, cx| {
                                        app.reign.confirm = None;
                                        cx.notify()
                                    }),
                                ))
                                .child(action_button(
                                    "reign-confirm",
                                    button,
                                    true,
                                    p,
                                    cx.listener(move |app, _, _, cx| {
                                        let action = match confirm {
                                            Confirm::Merge => Action::Sync(None),
                                            Confirm::Remove(id) => Action::Remove(id),
                                            Confirm::Leave => Action::Leave,
                                        };
                                        app.run_reign(action, cx)
                                    }),
                                )),
                        ),
                    );
                }
                let enabled = !state.busy() && state.confirm.is_none() && state.review.is_none();
                let mut list =
                    panel(p).child(row().flex_wrap().child(title("同步设备", p).flex_1()).when(
                        enabled,
                        |s| {
                            s.child(icon_button(
                                "reign-refresh",
                                Icon::Restart,
                                "刷新设备",
                                p,
                                cx.listener(|app, _, _, cx| app.run_reign(Action::Refresh, cx)),
                            ))
                            .when(owner, |s| {
                                s.child(action_button(
                                    "reign-invite",
                                    "复制配对码",
                                    false,
                                    p,
                                    cx.listener(|app, _, _, cx| app.run_reign(Action::Invite, cx)),
                                ))
                            })
                        },
                    ));
                for device in &directory.devices {
                    let id = device.id;
                    list = list.child(
                        row()
                            .flex_wrap()
                            .child(Icon::Devices.draw(16., p.text_muted))
                            .child(title(device.name.clone(), p).flex_1())
                            .when(device.this_device, |s| {
                                s.child(info("本机", p).text_color(p.accent))
                            })
                            .when(device.owner, |s| s.child(info("主设备", p)))
                            .when(enabled && owner && !device.owner, |s| {
                                s.child(icon_button(
                                    format!("remove-{}", rift_account::wire::fingerprint(&id)),
                                    Icon::Trash,
                                    "移除设备",
                                    p,
                                    cx.listener(move |app, _, _, cx| {
                                        app.reign.confirm = Some(Confirm::Remove(id));
                                        cx.notify()
                                    }),
                                ))
                            })
                            .when(enabled && !owner && device.this_device, |s| {
                                s.child(action_button(
                                    "reign-leave",
                                    "退出同步",
                                    false,
                                    p,
                                    cx.listener(|app, _, _, cx| {
                                        app.reign.confirm = Some(Confirm::Leave);
                                        cx.notify()
                                    }),
                                ))
                            }),
                    );
                }
                body = body.child(list);
            } else if !state.busy() {
                let mut form = panel(p)
                    .child(title("启用连接库同步", p))
                    .child(info("账号已登录。配对仅用于同步连接，不会共享终端。", p))
                    .child(self.render_col_input_box(
                        "reign-name",
                        FocusedTarget::ReignName,
                        &state.name,
                        "设备名称",
                        p,
                        cx,
                    ));
                if user.initialized() {
                    form = form
                        .child(info("在主设备的「账号与同步」中复制配对码", p))
                        .child(
                            row()
                                .child(self.render_row_input_box(
                                    "reign-code",
                                    FocusedTarget::ReignCode,
                                    &state.code,
                                    "粘贴一次性配对码",
                                    p,
                                    cx,
                                ))
                                .child(action_button(
                                    "reign-join",
                                    "加入",
                                    true,
                                    p,
                                    cx.listener(|app, _, _, cx| app.run_reign(Action::Join, cx)),
                                )),
                        );
                } else {
                    form = form.child(row().child(action_button(
                        "reign-create",
                        "设为首台设备",
                        true,
                        p,
                        cx.listener(|app, _, _, cx| app.run_reign(Action::Create, cx)),
                    )));
                }
                if state.failed {
                    form = form.child(row().child(action_button(
                        "reign-retry",
                        "刷新设备",
                        false,
                        p,
                        cx.listener(|app, _, _, cx| app.run_reign(Action::Refresh, cx)),
                    )));
                }
                body = body.child(form);
            }
            body = body.child(
                info(format!("服务指纹   {}", fp), p)
                    .text_size(px(11.))
                    .truncate(),
            );
        } else {
            let mut pane = panel(p)
                .p(px(if compact { 16. } else { 24. }))
                .gap(px(15.))
                .child(
                    row()
                        .child(symbol(Icon::Cloud, p))
                        .child(title("Reign 账号", p).text_size(px(17.))),
                )
                .child(info(
                    "登录后可在自己的设备间同步连接库。使用终端和文件传输无需登录。",
                    p,
                ));
            if !state.busy() {
                pane = pane.child(
                    row()
                        .flex_wrap()
                        .child(action_button(
                            "reign-login",
                            "浏览器登录",
                            true,
                            p,
                            cx.listener(|app, _, _, cx| app.login_reign(false, cx)),
                        ))
                        .child(action_button(
                            "reign-device-login",
                            "使用设备码",
                            false,
                            p,
                            cx.listener(|app, _, _, cx| app.login_reign(true, cx)),
                        ))
                        .child(icon_button(
                            "reign-endpoint",
                            Icon::Settings,
                            "设置 Reign 入口",
                            p,
                            cx.listener(|app, _, w, cx| {
                                let edit = !app.reign.origin_edit;
                                app.reign.origin_edit = edit;
                                app.set_focused_target(if edit {
                                    FocusedTarget::ReignOrigin
                                } else {
                                    FocusedTarget::None
                                });
                                w.focus(&app.focus_handle, cx);
                                app.sync_text_editor();
                                if edit {
                                    app.text_editor.select_all();
                                }
                                cx.notify()
                            }),
                        )),
                );
                if state.origin_edit {
                    pane = pane.child(col().gap(px(6.)).child(info("Reign 入口", p)).child(
                        self.render_col_input_box(
                            "reign-origin",
                            FocusedTarget::ReignOrigin,
                            &state.origin,
                            DEFAULT_PORTAL,
                            p,
                            cx,
                        ),
                    ));
                }
            }
            body = body.child(pane);
        }
        if !state.note.is_empty() || state.authenticating {
            let mut progress = row().flex_wrap().child(
                info(state.note.clone(), p)
                    .flex_1()
                    .when(state.failed, |s| s.text_color(p.warning)),
            );
            if state.authenticating {
                progress = progress.child(action_button(
                    "cancel-login",
                    "取消",
                    false,
                    p,
                    cx.listener(|app, _, _, cx| {
                        app.reign.cancel();
                        cx.notify()
                    }),
                ));
            }
            body = body.child(progress);
        }
        if let Some(user_code) = &state.user_code {
            body = body.child(
                title(user_code.to_string(), p)
                    .text_size(px(24.))
                    .text_color(p.accent),
            );
        }
        key("reign-page")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .overflow_y_scroll()
            .items_center()
            .pl(px(if compact { 14. } else { 26. }))
            .pr(px(if compact { 14. } else { 56. }))
            .pt(px(if compact || state.login.is_some() {
                20.
            } else {
                56.
            }))
            .pb(px(36.))
            .child(body)
            .into_any_element()
    }
}

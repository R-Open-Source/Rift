use super::*;
use gpui::{FontWeight, StatefulInteractiveElement};

fn key(id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div().id(id.clone()).debug_selector(move || id.to_string())
}
fn check(
    id: &'static str,
    label: &'static str,
    checked: bool,
    p: ThemePalette,
) -> gpui::Stateful<gpui::Div> {
    key(id)
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(p.text_secondary)
        .child(
            div()
                .size(px(15.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .border_1()
                .border_color(if checked { p.accent } else { p.text_muted })
                .when(checked, |s| {
                    s.bg(p.accent).child(Icon::Check.draw(12., p.bg_window))
                }),
        )
        .child(label)
}

fn row() -> gpui::Div {
    div().flex().items_center().gap(px(10.)).min_w(px(0.))
}
fn col() -> gpui::Div {
    div().flex().flex_col().min_w(px(0.))
}
fn panel(p: ThemePalette) -> gpui::Div {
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
fn title(text: impl Into<SharedString>, p: ThemePalette) -> gpui::Div {
    div()
        .min_w(px(0.))
        .truncate()
        .text_size(px(13.))
        .text_color(p.text_primary)
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}
fn info(text: impl Into<SharedString>, p: ThemePalette) -> gpui::Div {
    div()
        .min_w(px(0.))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(p.text_secondary)
        .child(text.into())
}
fn symbol(icon: Icon, p: ThemePalette) -> gpui::Div {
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

fn fingerprint_panel(label: &str, fp: &str, p: ThemePalette) -> gpui::Div {
    let mut lines = col()
        .p(px(11.))
        .rounded(px(7.))
        .bg(p.bg_window)
        .gap(px(5.))
        .child(info(label.to_owned(), p).text_size(px(11.)));
    for segment in fp.as_bytes().chunks(32) {
        lines = lines.child(
            div()
                .font_family("JetBrains Mono")
                .text_size(px(12.))
                .text_color(p.text_primary)
                .child(String::from_utf8_lossy(segment).into_owned()),
        );
    }
    lines
}

impl RiftApp {
    fn auto_sync_button(
        &self,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let enabled = self.settings.settings().reign_auto_sync;
        key("reign-auto-sync")
            .flex()
            .items_center()
            .gap(px(7.))
            .py(px(5.))
            .cursor_pointer()
            .child(info("自动同步", p))
            .child(workspace::motion::switch(if enabled { 1. } else { 0. }, p))
            .on_click(cx.listener(|app, _, _, cx| app.toggle_auto_sync(cx)))
    }
    fn public_key_button(
        &self,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        key("reign-public-key")
            .flex()
            .items_center()
            .gap(px(5.))
            .px(px(8.))
            .py(px(6.))
            .rounded(px(6.))
            .cursor_pointer()
            .text_size(px(12.))
            .text_color(p.accent)
            .hover(move |s| s.bg(p.accent_soft))
            .child(Icon::Key.draw(14., p.accent))
            .child(if self.reign.route_public.is_some() {
                "收起公钥"
            } else {
                "设备公钥"
            })
            .on_click(cx.listener(|app, _, _, cx| app.show_route_public(cx)))
    }
    fn public_key_view(&self, public: &str, p: ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let copy = public.to_owned();
        col()
            .p(px(12.))
            .rounded(px(8.))
            .bg(p.bg_window)
            .gap(px(6.))
            .child(
                row()
                    .child(title("本机 Route 公钥", p))
                    .child(div().flex_1())
                    .child(
                        key("reign-copy-public")
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .text_size(px(12.))
                            .text_color(p.accent)
                            .child(Icon::Copy.draw(14., p.accent))
                            .child("复制公钥")
                            .on_click(cx.listener(move |app, _, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    copy.clone(),
                                ));
                                app.reign.note = "已复制设备公钥".into();
                                app.reign.failed = false;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                info(public.to_owned(), p)
                    .font_family("JetBrains Mono")
                    .text_size(px(12.))
                    .text_color(p.text_primary),
            )
            .child(info("将公钥交给管理员，获取这台设备的专属码。", p))
    }

    fn reign_login_view(
        &self,
        p: ThemePalette,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let state = &self.reign;
        let mut pane = panel(p).p(px(if compact { 16. } else { 22. })).gap(px(14.));
        let heading = match &state.request {
            Some(Login::Link(l)) if l.switching() => "确认切换服务器",
            Some(Login::Link(_)) => "确认服务器",
            Some(Login::Verify(_)) => "核对服务器指纹",
            Some(Login::Consent(_)) => "登录并授权",
            None if state.restore_pending => "恢复已登录账号",
            None => "添加 Reign 服务器",
        };
        pane = pane.child(
            row()
                .child(symbol(Icon::Cloud, p))
                .child(title(heading, p).text_size(px(16.)).flex_1())
                .when(
                    state.request.is_none() && !state.busy() && !state.restore_pending,
                    |v| v.child(self.public_key_button(p, cx)),
                ),
        );
        if state.busy() {
            return pane;
        }
        let mut buttons = row().w_full().flex_wrap().justify_end();
        let (id, action) = match &state.request {
            None => {
                if state.restore_pending {
                    return pane
                        .child(info("登录信息仍在本机。请在 macOS 授权窗口中解锁钥匙串，恢复账号后会继续同步。", p))
                        .child(row().flex_wrap().justify_end()
                            .child(action_button("reign-use-other", "使用其他账号",false,p,
                                cx.listener(|app,_,_,cx|{
                                    app.reign.restore_pending=false;
                                    app.reign.note.clear();
                                    app.reign.failed=false;
                                    app.reign.origin.clear();
                                    app.focus_reign(cx);
                                    cx.notify()
                                })))
                            .child(action_button(
                                "reign-unlock",
                                "解锁并恢复",
                                true,
                                p,
                                cx.listener(|app, _, _, cx| app.restore_reign(true, cx)),
                            )));
                }
                if let Some(public) = &state.route_public {
                    pane = pane.child(self.public_key_view(public, p, cx));
                }
                pane = pane
                    .child(
                        row()
                            .w_full()
                            .child(col().flex_1().child(self.render_col_input_box(
                                "reign-origin",
                                FocusedTarget::ReignOrigin,
                                &state.origin,
                                "Route 地址或完整链接",
                                p,
                                cx,
                            )))
                            .child(action_button(
                                "reign-paste",
                                "粘贴",
                                false,
                                p,
                                cx.listener(|app, _, _, cx| app.paste_route(cx)),
                            )),
                    )
                    .child(
                        check(
                            "reign-sync-opt-in",
                            "同时授权连接库同步",
                            state.wants_sync,
                            p,
                        )
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.reign.wants_sync = !app.reign.wants_sync;
                            cx.notify();
                        })),
                    );
                if Login::can_recheck(&state.origin) {
                    buttons = buttons.child(
                        key("reign-recheck")
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(p.text_muted)
                            .hover(move |s| s.text_color(p.text_primary))
                            .child("重新核对指纹")
                            .on_click(cx.listener(|app, _, _, cx| app.login_reign(true, cx))),
                    );
                }
                buttons = buttons.child(div().flex_1()).child(action_button(
                    "reign-skip",
                    "暂不登录",
                    false,
                    p,
                    cx.listener(|app, _, window, cx| app.show_library(window, cx)),
                ));
                ("reign-login", "继续")
            }
            Some(Login::Link(link)) => {
                let (kind, caption) = if link.is_device() {
                    ("设备专属码 · 入口 ID", "配对指纹 · SHA-256")
                } else {
                    ("通用码 · 服务器地址", "根证书指纹 · SHA-256")
                };
                pane = pane
                    .child(
                        col().gap(px(4.)).child(info(kind, p)).child(
                            div()
                                .text_size(px(14.))
                                .text_color(p.text_primary)
                                .child(link.destination().to_owned()),
                        ),
                    )
                    .child(fingerprint_panel(caption, link.fingerprint(), p))
                    .child(info("请核对目标，仅在链接来自可信管理员时继续。", p));
                ("reign-confirm-link", "信任并继续")
            }
            Some(Login::Verify(candidate)) => {
                pane = pane
                    .child(title(state.origin.trim().to_owned(), p))
                    .child(fingerprint_panel("SHA-256", &candidate.fingerprint(), p))
                    .child(info(
                        "向管理员索取指纹，或在服务器上运行 reign route-info。",
                        p,
                    ))
                    .child(self.render_col_input_box(
                        "reign-pin",
                        FocusedTarget::ReignPin,
                        &state.pin,
                        "粘贴独立获取的 64 位指纹",
                        p,
                        cx,
                    ));
                ("reign-verify", "核对并继续")
            }
            Some(Login::Consent(auth)) => {
                pane = pane.child(
                    col()
                        .gap(px(4.))
                        .child(title(auth.app_name().to_owned(), p))
                        .child(info(auth.address().to_owned(), p).truncate()),
                );
                let mut scopes = col().gap(px(5.)).id("reign-permissions");
                for (scope, label) in auth.permissions() {
                    let label = label
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(160)
                        .collect::<String>();
                    scopes = scopes.child(
                        row()
                            .child(Icon::Check.draw(13., p.accent))
                            .child(info(label, p).flex_1())
                            .when(!compact, |s| {
                                s.child(
                                    info(scope.to_owned(), p)
                                        .text_size(px(11.))
                                        .text_color(p.text_muted),
                                )
                            }),
                    );
                }
                pane = pane
                    .child(scopes)
                    .child(self.render_col_input_box(
                        "reign-user",
                        FocusedTarget::ReignUser,
                        &state.username,
                        "账号",
                        p,
                        cx,
                    ))
                    .child(self.render_col_input_box(
                        "reign-password",
                        FocusedTarget::ReignPassword,
                        &state.password,
                        "密码",
                        p,
                        cx,
                    ));
                ("reign-approve", "登录并授权")
            }
        };
        if state.request.is_some() {
            buttons = buttons.child(action_button(
                "reign-cancel",
                "取消",
                false,
                p,
                cx.listener(|app, _, _, cx| app.cancel_login(cx)),
            ));
        }
        pane.child(buttons.child(action_button(
            id,
            action,
            true,
            p,
            cx.listener(|app, _, _, cx| app.login_reign(false, cx)),
        )))
    }

    pub(in crate::app) fn render_reign(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let compact = width < 590.;
        let state = &self.reign;
        let mut body = col().w_full().max_w(px(636.)).gap(px(14.)).flex_shrink_0();
        if state.request.is_some() || state.login.is_none() {
            body = body
                .max_w(px(512.))
                .child(self.reign_login_view(p, compact, cx));
        } else if let Some(user) = &state.login {
            // Periodic revision checks keep the panel layout stable.
            let show_controls = !state.busy() || state.auto.running;
            let fp = user.fingerprint();
            let mut header = row().flex_wrap().child(symbol(Icon::Identity, p)).child(
                col()
                    .flex_1()
                    .gap(px(2.))
                    .child(title(user.name().to_string(), p).text_size(px(16.)))
                    .child(info(user.address().to_string(), p).truncate()),
            );
            if show_controls {
                header = header
                    .child(self.public_key_button(p, cx))
                    .child(action_button(
                        "reign-logout",
                        "退出登录",
                        false,
                        p,
                        cx.listener(|app, _, _, cx| app.run_reign(Action::Logout, cx)),
                    ));
            }
            body = body.child(header);
            if let Some(public) = &state.route_public {
                body = body.child(self.public_key_view(public, p, cx));
            }
            if !user.sync_enabled() {
                body = body.child(
                    panel(p).child(
                        row()
                            .flex_wrap()
                            .child(
                                col()
                                    .flex_1()
                                    .gap(px(5.))
                                    .child(title("连接库同步", p))
                                    .child(info("未开启，连接仅保存在本机", p)),
                            )
                            .when(show_controls, |s| {
                                s.child(action_button(
                                    "reign-enable-sync",
                                    "授权同步",
                                    true,
                                    p,
                                    cx.listener(|app, _, _, cx| app.login_reign(false, cx)),
                                ))
                            }),
                    ),
                );
            } else if let Some(directory) = &state.directory {
                let owner = directory.devices.iter().any(|d| d.this_device && d.owner);
                let mut sync =
                    panel(p).child(
                        row()
                            .flex_wrap()
                            .child(symbol(Icon::Cloud, p))
                            .child(col().flex_1().gap(px(3.)).child(title("连接库", p)).child(
                                info(format!("端到端加密 · 版本 {}", directory.revision), p),
                            ))
                            .child(self.auto_sync_button(p, cx))
                            .when(
                                show_controls && state.confirm.is_none() && state.review.is_none(),
                                |s| {
                                    s.child(action_button(
                                        "reign-sync",
                                        if state.auto.running {
                                            "同步中…"
                                        } else if state.auto.paused
                                            && state.failed
                                            && CredentialVault::requires_unlock(&state.note)
                                        {
                                            "解锁并同步"
                                        } else {
                                            "立即同步"
                                        },
                                        true,
                                        p,
                                        cx.listener(|app, _, _, cx| {
                                            if app.reign.busy() {
                                                return;
                                            }
                                            if !app.reign.reviewed || app.reign.include_keys {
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
                                        app.reign.include_keys = false;
                                        app.reign.note =
                                            "已暂缓合并，点击「立即同步」可重新核对".into();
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
                    sync = sync.child(info("同步连接、分组及已保存的登录凭据。", p));
                    if show_controls && state.confirm.is_none() {
                        sync = sync.child(
                            check(
                                "reign-include-keys",
                                "仅本次手动同步包含 SSH 私钥和口令",
                                state.include_keys,
                                p,
                            )
                            .on_click(cx.listener(|app, _, _, cx| {
                                if app.reign.busy() {
                                    return;
                                }
                                app.reign.include_keys = !app.reign.include_keys;
                                cx.notify();
                            })),
                        );
                    }
                }
                body = body.child(sync);
                if let Some(confirm) = state.confirm {
                    let (question, button) = match confirm {
                        Confirm::Merge => (
                            if state.include_keys {
                                format!(
                                    "与「{}」同步连接和登录凭据？本次包含绑定的 SSH 私钥、证书和已保存的口令。其他已配对设备可取回并使用它们。",
                                    user.name()
                                )
                            } else {
                                format!(
                                    "与「{}」同步连接和登录凭据？已配对设备可以使用已保存的密码和访问密钥。本次不同步 SSH 私钥。",
                                    user.name()
                                )
                            },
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
                                        app.reign.include_keys = false;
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
                let enabled = show_controls && state.confirm.is_none() && state.review.is_none();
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
            } else if state.directory_pending {
                body = body.child(
                    panel(p).child(
                        row()
                            .flex_wrap()
                            .child(title("连接库", p).flex_1())
                            .child(self.auto_sync_button(p, cx))
                            .child(action_button(
                                "reign-retry",
                                if CredentialVault::requires_unlock(&state.note) {
                                    "解锁并重试"
                                } else {
                                    "重新连接"
                                },
                                true,
                                p,
                                cx.listener(|app, _, _, cx| app.run_reign(Action::Refresh, cx)),
                            )),
                    ),
                );
            } else if show_controls {
                let mut form = panel(p)
                    .child(
                        row()
                            .flex_wrap()
                            .child(title("加入加密连接库", p).flex_1())
                            .child(self.auto_sync_button(p, cx)),
                    )
                    .child(info(
                        if self.settings.settings().reign_auto_sync {
                            "配对后自动合并连接和已保存的登录凭据，SSH 私钥仅手动同步。"
                        } else {
                            "配对后可手动合并连接和登录凭据。"
                        },
                        p,
                    ))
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
            if !fp.is_empty() {
                body = body.child(
                    info(format!("连接库指纹   {fp}"), p)
                        .text_size(px(11.))
                        .truncate(),
                );
            }
        }
        if (!state.note.is_empty()
            && !(state.restore_pending && CredentialVault::requires_unlock(&state.note)))
            || state.authenticating
        {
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
                        app.cancel_login(cx);
                        cx.notify()
                    }),
                ));
            }
            body = body.child(progress);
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
            .pt(px(
                if compact || state.login.is_some() || state.request.is_some() {
                    20.
                } else {
                    56.
                },
            ))
            .pb(px(36.))
            .child(body)
            .into_any_element()
    }
}

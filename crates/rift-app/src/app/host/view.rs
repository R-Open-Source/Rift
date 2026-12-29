use super::*;
use gpui::{Animation, AnimationExt, SharedString};

fn item(id: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    div().id(id.clone()).debug_selector(move || id.to_string())
}

impl RiftApp {
    pub(in crate::app) fn host_sheet(
        &self,
        content: impl IntoElement + Styled + 'static,
        viewport: gpui::Size<gpui::Pixels>,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let content = if self.motion_enabled(cx) {
            content
                .with_animation(
                    "host-sheet-open",
                    Animation::new(Duration::from_millis(170))
                        .with_easing(|v| 1. - (1. - v).powi(3)),
                    |s, t| {
                        s.relative()
                            .left(px(24. * (1. - t)))
                            .opacity(0.65 + 0.35 * t)
                    },
                )
                .into_any_element()
        } else {
            content.into_any_element()
        };
        let picker = self.host_form.picker;
        let host = !self.host_form.creating_key && self.host_form.identity.is_none();
        item("new-profile-modal-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .when(host, |s| {
                s.items_start()
                    .pt(px(if viewport.height < px(700.) { 12. } else { 48. }))
            })
            .justify_end()
            .pr(px(12.))
            .bg(gpui::rgba(if self.is_dark_mode() {
                0x05060a75
            } else {
                0x20223440
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |app, _, _, cx| {
                    if !app.host_form.saving {
                        if picker.is_some() {
                            app.close_host_picker();
                        } else {
                            app.close_new_profile_modal();
                        }
                        cx.notify();
                    }
                }),
            )
            .child(content)
            .when_some(picker, |s, kind| {
                s.child(self.host_dropdown(kind, viewport, p, cx))
            })
            .when(self.host_form.saving, |s| {
                s.child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                )
            })
            .into_any_element()
    }
}

pub(in crate::app) fn auth_kind(identity: &LoginIdentity) -> String {
    if identity.protocol == ProtocolKind::S3 {
        return "S3  ·  访问密钥".into();
    }
    let kind = match (identity.key_path.is_some(), identity.has_password) {
        (true, true) => "私钥和密码",
        (true, false) => "私钥",
        (false, true) => "密码",
        (false, false) => "SSH 代理",
    };
    format!(
        "{}  ·  {}  ·  {kind}",
        identity.protocol.short_label(),
        identity.username
    )
}

impl RiftApp {
    fn gateway_field(&self, compact: bool, p: ThemePalette, cx: &mut Context<Self>) -> gpui::Div {
        let mut row = div().flex().gap(px(6.)).items_end().flex_shrink_0();
        if let Some(id) = &self.draft.jump_profile_id {
            let selected = self.store.get(id);
            let title = selected
                .map_or("跳板机已失效，请重新选择", |c| c.name.as_str())
                .to_owned();
            row = row.child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(div().text_xs().text_color(p.text_secondary).child("跳板机"))
                    .child(
                        item("host-selected-gateway")
                            .relative()
                            .child(self.host_form.anchors.marker(Picker::Gateway))
                            .flex()
                            .items_center()
                            .h(px(34.))
                            .rounded(px(7.))
                            .pl(px(10.))
                            .pr(px(3.))
                            .gap(px(7.))
                            .bg(p.accent_soft)
                            .button_motion()
                            .on_click(cx.listener(|app, _, window, cx| {
                                app.toggle_picker(Picker::Gateway, window, cx)
                            }))
                            .child(Icon::Server.draw(15., p.accent))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .truncate()
                                    .text_color(p.accent)
                                    .child(title),
                            )
                            .child(
                                icon_button(
                                    "host-direct",
                                    Icon::Close,
                                    "移除跳板机并恢复直连",
                                    p,
                                    cx.listener(|app, _, _, cx| {
                                        cx.stop_propagation();
                                        app.close_host_picker();
                                        app.draft.jump_profile_id = None;
                                        app.draft.error = None;
                                        app.focused_target = FocusedTarget::ProfileJumpHost;
                                        cx.notify();
                                    }),
                                )
                                .size(px(25.)),
                            )
                            .child(self.picker_arrow(
                                Picker::Gateway,
                                "host-gateways".into(),
                                p,
                                cx,
                            )),
                    ),
            );
        } else {
            row = row.child(self.render_row_input_box(
                "modal-jump-host",
                FocusedTarget::ProfileJumpHost,
                &self.draft.jump_host,
                if compact {
                    "可选，用户名@主机:端口"
                } else {
                    "留空直连，或填 user@host:22"
                },
                p,
                cx,
            ));
        }
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(6.))
            .child(row);
        if let Some(gateway) = self
            .draft
            .jump_profile_id
            .as_deref()
            .and_then(|id| self.store.get(id))
        {
            let mut route = vec!["本机".to_owned()];
            if let Ok(hops) = self.store.ssh_gateways(gateway) {
                route.extend(route_labels(&hops, gateway));
            }
            route.push(gateway.name.clone());
            route.push(if self.draft.host.trim().is_empty() {
                "目标主机".into()
            } else {
                self.draft.host.trim().into()
            });
            let path = route.join("  →  ");
            panel = panel.child(
                item("host-route")
                    .text_color(p.text_secondary)
                    .text_size(px(11.5))
                    .tooltip(hint(path.clone(), p))
                    .child(div().truncate().text_ellipsis_middle().child(path)),
            );
        }
        panel
    }

    pub(in crate::app) fn storage_login_fields(
        &self,
        p: ThemePalette,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut fields = div()
            .flex()
            .flex_col()
            .gap(px(if compact { 6. } else { 10. }))
            .flex_shrink_0();
        let identity = self.host_form.identity.as_ref();
        if identity.is_some() {
            fields = fields.child(self.render_col_input_box(
                "modal-profile-name",
                FocusedTarget::ProfileName,
                &self.draft.name,
                "例如 团队共享",
                p,
                cx,
            ));
        } else if self.is_editing_profile() {
            fields = fields.child(self.login_controls(p, cx));
        }
        let unchanged = self.has_saved_login() || identity.is_some_and(|e| e.has_password);
        let selected = self.host_form.selected.is_some();
        let placeholder = if selected {
            "使用通用凭据"
        } else if self.host_form.copy_credentials {
            "留空沿用原凭据"
        } else if unchanged {
            "留空不修改"
        } else if identity.is_some() {
            "必填"
        } else {
            "可选，连接时填写"
        };
        let password = self.render_row_input_box(
            "modal-storage-password",
            FocusedTarget::ProfilePassword,
            &self.host_form.secret,
            placeholder,
            p,
            cx,
        );
        let row = div().flex().items_end().gap(px(10.)).flex_shrink_0();
        if self.draft.protocol == ProtocolKind::S3 {
            fields = fields
                .child(
                    row.child(self.render_row_input_box(
                        "modal-s3-access-id",
                        FocusedTarget::ProfileAccessId,
                        &self.host_form.access_id,
                        placeholder,
                        p,
                        cx,
                    ))
                    .child(password),
                )
                .child(self.render_col_input_box(
                    "modal-s3-token",
                    FocusedTarget::ProfileToken,
                    &self.host_form.token,
                    if selected {
                        "使用通用凭据"
                    } else {
                        "可选，临时密钥使用"
                    },
                    p,
                    cx,
                ));
        } else if identity.is_some() {
            fields = fields.child(
                row.child(self.render_row_input_box(
                    "modal-username",
                    FocusedTarget::ProfileUsername,
                    &self.draft.username,
                    "用户名",
                    p,
                    cx,
                ))
                .child(password),
            );
        } else {
            fields = fields.child(row.child(password));
        }
        fields
    }

    pub(in crate::app) fn ssh_fields(
        &self,
        p: ThemePalette,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        if let Some(key) = &self.host_form.key_text {
            let from_file = key.source().is_some();
            let fields = [
                (
                    "modal-profile-name",
                    FocusedTarget::ProfileName,
                    self.draft.name.as_str(),
                    "可选，留空按公钥指纹命名",
                ),
                (
                    "import-private-key",
                    FocusedTarget::PrivateKeyText,
                    key.private.as_str(),
                    "输入或粘贴完整的 OpenSSH 或 PEM 私钥",
                ),
                (
                    "import-public-key",
                    FocusedTarget::PublicKeyText,
                    key.public.as_str(),
                    "留空时从私钥生成",
                ),
                (
                    "import-certificate",
                    FocusedTarget::CertificateText,
                    key.certificate.as_str(),
                    "粘贴 OpenSSH 用户证书",
                ),
                (
                    "modal-ssh-password",
                    FocusedTarget::ProfilePassword,
                    self.host_form.secret.as_str(),
                    "仅加密私钥需要填写",
                ),
            ];
            return div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(10.))
                .children(
                    fields
                        .into_iter()
                        .map(|(id, field, value, hint)| {
                            self.render_col_input_box(id, field, value, hint, p, cx)
                        })
                        .collect::<Vec<_>>(),
                )
                .child(
                    item("key-import-file")
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .gap(px(6.))
                        .py(px(12.))
                        .rounded(px(9.))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.bg_input)
                        .text_color(p.text_secondary)
                        .text_size(px(12.))
                        .button_motion()
                        .child(Icon::Folder.draw(19., p.accent))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .child("拖入私钥文件，或")
                                .child(div().text_color(p.accent).child("从文件导入")),
                        )
                        .drag_over::<gpui::ExternalPaths>(move |s, _, _, _| {
                            s.bg(p.accent_soft).border_color(p.accent)
                        })
                        .hover(move |s| s.border_color(p.accent).bg(p.accent_soft))
                        .on_drop(cx.listener(|app, paths: &gpui::ExternalPaths, _, cx| {
                            cx.stop_propagation();
                            app.read_keys(paths.paths().to_vec(), false, cx);
                        }))
                        .on_click(cx.listener(|app, _, _, cx| app.choose_keys(false, cx))),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_muted)
                        .child(if from_file {
                            "引用原文件。修改名称或密钥内容后，将另存到本机。"
                        } else {
                            "仅保存在本机，保留原有加密方式。未加密的私钥仍为明文。"
                        }),
                );
        }
        if self.host_form.creating_key {
            return div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(12.))
                .child(self.render_col_input_box(
                    "modal-profile-name",
                    FocusedTarget::ProfileName,
                    &self.draft.name,
                    "如，id_work",
                    p,
                    cx,
                ))
                .child(self.render_col_input_box(
                    "modal-ssh-password",
                    FocusedTarget::ProfilePassword,
                    &self.host_form.secret,
                    "留空则生成无口令私钥",
                    p,
                    cx,
                ))
                .child(self.render_col_input_box(
                    "key-confirmation",
                    FocusedTarget::KeyConfirmation,
                    &self.host_form.confirm,
                    "设置口令后请再次输入",
                    p,
                    cx,
                ))
                .child(
                    div()
                        .text_size(px(12.))
                        .debug_selector(|| "key-passphrase-hint".into())
                        .text_color(if self.host_form.secret.is_empty() {
                            p.warning
                        } else {
                            p.text_secondary
                        })
                        .child(if self.host_form.secret.is_empty() {
                            "留空时私钥文件未加密。拿到文件的人可以直接使用它。"
                        } else {
                            "私钥将使用口令加密。请妥善保管口令，遗失后无法恢复。"
                        }),
                );
        }
        let identity = self.host_form.identity.is_some();
        let gap = if compact { 5. } else { 12. };
        let mut fields = div().flex().flex_col().gap(px(gap)).flex_shrink_0();
        let row = || div().flex().items_end().gap(px(10.)).flex_shrink_0();
        if identity {
            fields = fields.child(self.render_col_input_box(
                "modal-profile-name",
                FocusedTarget::ProfileName,
                &self.draft.name,
                "例如 开发环境",
                p,
                cx,
            ));
        } else {
            let address = if compact {
                self.render_host_port_user(p, cx)
            } else {
                row()
                    .child(self.render_row_input_box(
                        "modal-host",
                        FocusedTarget::ProfileHost,
                        &self.draft.host,
                        "IP 地址或主机名",
                        p,
                        cx,
                    ))
                    .child(div().w(px(92.)).flex().flex_shrink_0().child(
                        self.render_row_input_box(
                            "modal-port",
                            FocusedTarget::ProfilePort,
                            &self.draft.port,
                            "22",
                            p,
                            cx,
                        ),
                    ))
                    .into_any_element()
            };
            fields = fields.child(address);
            if self.is_editing_profile() {
                fields = fields.child(self.login_controls(p, cx));
            }
        }
        let placeholder = if self
            .host_form
            .selected
            .as_ref()
            .is_some_and(|s| s.has_password)
        {
            "使用通用凭据"
        } else if self.host_form.copy_credentials && self.host_form.selected.is_none() {
            "留空沿用原密码"
        } else if self.has_saved_login()
            || self
                .host_form
                .identity
                .as_ref()
                .is_some_and(|s| s.has_password)
        {
            "留空不修改"
        } else {
            "可选，连接时填写"
        };
        let password = self.render_row_input_box(
            "modal-ssh-password",
            FocusedTarget::ProfilePassword,
            &self.host_form.secret,
            placeholder,
            p,
            cx,
        );
        let key = self.render_row_input_box(
            "modal-key-path",
            FocusedTarget::ProfileKeyPath,
            &self.draft.key_path,
            if compact {
                "选择或输入路径"
            } else {
                "可选，留空使用本机默认密钥或密码"
            },
            p,
            cx,
        );
        let browse = icon_button(
            "host-key-file",
            Icon::Folder,
            "选择本地私钥文件",
            p,
            cx.listener(|app, _, _, cx| app.choose_keys(true, cx)),
        )
        .size(px(31.));
        if compact && !identity {
            fields = fields
                .child(row().child(password).child(key).child(browse))
                .child(self.gateway_field(true, p, cx));
        } else {
            fields = fields
                .child(
                    row()
                        .child(self.render_row_input_box(
                            "modal-username",
                            FocusedTarget::ProfileUsername,
                            &self.draft.username,
                            "用户名",
                            p,
                            cx,
                        ))
                        .child(password),
                )
                .child(row().child(key).child(browse));
            if !identity {
                fields = fields.child(self.gateway_field(false, p, cx));
            }
        }
        if !identity {
            return fields;
        }
        fields.child(
            div()
                .flex_shrink_0()
                .text_size(px(11.))
                .text_color(p.text_muted)
                .child(if identity {
                    "可在多个 SSH 连接中选用。"
                } else {
                    "通过内置 SSH 连接，登录时可以输入密码。"
                }),
        )
    }
}

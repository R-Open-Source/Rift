use super::*;

fn heading(label: &'static str, count: usize, p: ThemePalette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(9.))
        .flex_shrink_0()
        .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
        .child(
            div()
                .text_color(p.text_muted)
                .text_size(px(12.))
                .child(count.to_string()),
        )
}
fn tile(icon: Icon, p: ThemePalette) -> gpui::Div {
    let (background, ink) = match icon {
        Icon::Server => p.protocol_badge(ProtocolKind::Ssh),
        Icon::Archive => p.protocol_badge(ProtocolKind::Sftp),
        Icon::Cloud => p.protocol_badge(ProtocolKind::S3),
        Icon::Drive => p.protocol_badge(ProtocolKind::Smb),
        _ => (p.accent_soft, p.accent),
    };
    div()
        .size(px(36.))
        .rounded(px(10.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .bg(background)
        .child(icon.draw(19., ink))
}
fn caption(title: String, subtitle: String, p: ThemePalette) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .child(
            div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_size(px(13.))
                .child(title),
        )
        .child(
            div()
                .truncate()
                .text_size(px(11.5))
                .text_color(p.text_muted)
                .child(subtitle),
        )
}
fn grid() -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_start()
        .flex_shrink_0()
        .gap(px(10.))
}
fn credential_row() -> gpui::Div {
    div()
        .h(px(66.))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
        .flex_shrink_0()
}
fn actions() -> gpui::Div {
    div().flex().flex_shrink_0().items_center().gap(px(1.))
}
fn card(width: f32, p: ThemePalette) -> gpui::Div {
    div()
        .w(px(width))
        .h(px(68.))
        .flex()
        .items_center()
        .gap(px(if width < 282. { 5. } else { 9. }))
        .px(px(12.))
        .flex_shrink_0()
        .rounded(px(10.))
        .border_1()
        .border_color(p.border)
        .bg(p.bg_surface)
}

impl RiftApp {
    pub fn open_keychain(&mut self, cx: &mut Context<Self>) {
        self.enter_library(true);
        self.management.key_filter = None;
        self.management
            .credential_scroll
            .set_offset(Default::default());
        self.management.remove_identity = None;
        self.management.credential_error = None;
        self.refresh_local_keys(cx);
        cx.notify();
    }
    pub(in crate::app) fn cancel_credential_action(&mut self) -> bool {
        self.hide_credential()
            || self.management.remove_identity.take().is_some()
            || self.management.key_filter.take().is_some()
    }

    pub(in crate::app) fn profile_saved(&mut self, profile: &ConnectionProfile) {
        if profile.kind() == ProtocolKind::Ssh
            && !self.host_form.nested()
            && self
                .active_tab()
                .is_some_and(|t| matches!(t.kind, TabKind::PortForwards))
            && let Some(d) = &mut self.management.draft
        {
            d.gateway = Some(Gateway {
                profile: profile.clone(),
                session: None,
            });
            d.choosing = false;
        }
        self.hide_credential();
    }

    pub(super) fn clear_old_credentials(&mut self, cx: &mut Context<Self>) {
        if self.management.cleanup.is_empty() {
            return;
        }
        let profiles = std::mem::take(&mut self.management.cleanup);
        let vault = self.vault.clone();
        cx.spawn(async move |this, cx| {
            let error = cx
                .background_executor()
                .spawn(async move {
                    let mut warning = None;
                    for profile in profiles {
                        if let Err(e) = vault.forget_profile(&profile) {
                            warning = Some(e);
                        }
                    }
                    warning
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(error) = error {
                    app.status_message = format!("未能清除保存的凭据，{error}");
                    app.management.credential_error = Some(error);
                }
                cx.notify();
            });
        })
        .detach();
    }
    pub(in crate::app) fn render_keychain(
        &self,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pad = if width < 540. { 14. } else { 26. };
        let right = workspace::glass::TOOL_CLEARANCE;
        let available = width - pad - right - 1.;
        let cols = ((available + 10.) / 282.).floor().max(1.);
        let item_width = ((available + 10.) / cols - 10.).floor();
        let mut list = div()
            .id("keychain-list")
            .debug_selector(|| "keychain-list".into())
            .track_scroll(&self.management.credential_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .pr(px(right))
            .pl(px(pad))
            .pt(px(9.))
            .pb(px(22.))
            .gap(px(12.));
        if let Some(e) = &self.management.credential_error {
            list = list.child(div().text_color(p.danger).child(e.clone()));
        }
        let mut keys = self.known_keys();
        let query = self.management.credential_query.trim().to_lowercase();
        let matches = |text: &str| text.to_lowercase().contains(&query);
        let selected = self
            .management
            .key_filter
            .as_ref()
            .filter(|path| keys.contains_key(*path));
        let mut identities: Vec<_> = self.settings.settings().login_identities.iter().collect();
        if let Some(path) = selected {
            let matches = |p: &std::path::Path| self.local_key_path(p) == *path;
            identities.retain(|r| r.key_path.as_deref().is_some_and(matches));
        }
        // Search only visible metadata. No secret values are read to populate or filter the list.
        if !query.is_empty() {
            keys.retain(|path, kind| matches(&path.to_string_lossy()) || matches(kind));
            identities.retain(|identity| {
                matches(&identity.name)
                    || matches(identity.protocol.short_label())
                    || matches(&identity.username)
                    || identity
                        .key_path
                        .as_ref()
                        .is_some_and(|path| matches(&path.to_string_lossy()))
            });
        }
        list = list.child(
            heading("通用凭据", identities.len(), p)
                .debug_selector(|| "keychain-identities".into())
                .when(width >= 570., |s| {
                    s.child(div().flex_1()).child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(rift_desktop::STORE_NAME),
                    )
                }),
        );
        if identities.is_empty() {
            list = list.child(div().text_size(px(12.)).text_color(p.text_muted).child(
                if !query.is_empty() {
                    "没有匹配的通用凭据"
                } else if selected.is_some() {
                    "此密钥未关联通用凭据"
                } else {
                    "新建一套凭据，可在多个连接中选用。"
                },
            ));
        } else {
            let mut cards = grid();
            for identity in identities {
                let id = identity.id.clone();
                let key = LoginKey::for_identity(identity);
                let mut row = credential_row().child(tile(Icon::protocol(identity.protocol), p));
                if self.management.removing_identities.contains(&id) {
                    row = row.child(caption(identity.name.clone(), "正在删除…".into(), p));
                } else if self.management.remove_identity.as_ref() == Some(&id) {
                    row = row
                        .child(caption(
                            identity.name.clone(),
                            "删除通用凭据？已保存的连接不受影响".into(),
                            p,
                        ))
                        .child(icon_button(
                            "identity-keep",
                            Icon::Close,
                            "取消",
                            p,
                            cx.listener(|app, _, _, cx| {
                                app.management.remove_identity = None;
                                cx.notify();
                            }),
                        ))
                        .child(action_button(
                            "identity-delete-confirm",
                            "删除",
                            true,
                            ThemePalette {
                                accent: p.danger,
                                ..p
                            },
                            cx.listener(move |app, _, _, cx| app.delete_identity(id.clone(), cx)),
                        ));
                } else {
                    let use_identity = identity.clone();
                    let edit_identity = identity.clone();
                    row = row
                        .child(caption(
                            identity.name.clone(),
                            host::view::auth_kind(identity),
                            p,
                        ))
                        .child(
                            actions()
                                .when(identity.has_password, |s| {
                                    s.child(self.credential_eye(
                                        format!("identity-reveal-{id}"),
                                        &key,
                                        None,
                                        identity.protocol,
                                        p,
                                        cx,
                                    ))
                                })
                                .child(
                                    icon_button(
                                        format!("identity-use-{id}"),
                                        Icon::Plus,
                                        "使用这套凭据新建连接",
                                        p,
                                        cx.listener(move |app, _, _, cx| {
                                            app.open_new_profile_modal(Some(use_identity.protocol));
                                            app.fill_identity(use_identity.clone());
                                            app.focused_target =
                                                if use_identity.protocol == ProtocolKind::S3 {
                                                    FocusedTarget::ProfileS3Bucket
                                                } else {
                                                    FocusedTarget::ProfileHost
                                                };
                                            cx.notify();
                                        }),
                                    )
                                    .size(px(25.)),
                                )
                                .child(
                                    icon_button(
                                        format!("identity-edit-{id}"),
                                        Icon::Edit,
                                        "编辑通用凭据",
                                        p,
                                        cx.listener(move |app, _, _, cx| {
                                            app.open_identity(edit_identity.clone());
                                            cx.notify();
                                        }),
                                    )
                                    .size(px(25.)),
                                )
                                .child(
                                    icon_button(
                                        format!("identity-remove-{id}"),
                                        Icon::Trash,
                                        "删除通用凭据",
                                        p,
                                        cx.listener(move |app, _, _, cx| {
                                            app.management.remove_identity = Some(id.clone());
                                            cx.notify();
                                        }),
                                    )
                                    .size(px(25.)),
                                ),
                        );
                }
                cards = cards.child(self.credential_card(row, &key, item_width, p));
            }
            list = list.child(cards);
        }

        let title = heading("SSH 密钥", keys.len(), p)
            .flex_wrap()
            .mt(px(10.))
            .debug_selector(|| "keychain-keys".into())
            .child(
                icon_button(
                    "credential-create-key",
                    Icon::Plus,
                    "新建密钥",
                    p,
                    cx.listener(|app, _, _, cx| {
                        app.open_key_form();
                        cx.notify();
                    }),
                )
                .size(px(24.)),
            )
            .child(
                div()
                    .id("credential-import-key")
                    .debug_selector(|| "credential-import-key".into())
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .h(px(25.))
                    .px(px(7.))
                    .text_size(px(12.))
                    .text_color(p.text_secondary)
                    .rounded(px(6.))
                    .button_motion()
                    .hover(move |s| s.bg(p.bg_elevated))
                    .tooltip(hint("输入或导入 SSH 密钥", p))
                    .child(Icon::Folder.draw(15., p.text_secondary))
                    .when(width >= 270., |s| s.child("导入密钥"))
                    .on_click(cx.listener(|app, _, _, cx| {
                        app.open_key_import();
                        cx.notify();
                    })),
            );
        list = list.child(title);
        if keys.is_empty() {
            list = list.child(div().text_size(px(12.)).text_color(p.text_muted).child(
                if query.is_empty() {
                    "可直接输入私钥，也可以选择本机文件。"
                } else {
                    "没有匹配的密钥"
                },
            ));
        } else {
            let mut cards = grid();
            for (index, (path, kind)) in keys.into_iter().enumerate() {
                let name = path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let on = selected == Some(&path);
                let choice = path.clone();
                let use_key = path.clone();
                let copied = self.management.copied_key.as_ref() == Some(&path);
                let public_path = path.clone();
                let local_path = path.clone();
                let mut row = card(item_width, p)
                    .when(on, |s| s.bg(p.accent_soft))
                    .child(
                        div()
                            .id(SharedString::from(format!("identity-key-{index}")))
                            .debug_selector(move || format!("identity-key-{index}"))
                            .flex()
                            .flex_1()
                            .min_w(px(0.))
                            .items_center()
                            .gap(px(10.))
                            .button_motion()
                            .tooltip(hint(format!("{}  ·  筛选关联凭据", path.display()), p))
                            .child(tile(Icon::Key, p))
                            .child(caption(name, kind, p))
                            .when(on, |s| s.child(Icon::Check.draw(15., p.accent)))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.hide_credential();
                                app.management.key_filter = (!on).then(|| choice.clone());
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button(
                            format!("copy-key-{index}"),
                            if copied { Icon::Check } else { Icon::Copy },
                            if copied {
                                "已复制公钥"
                            } else {
                                "复制公钥"
                            },
                            p,
                            cx.listener(move |app, _, _, cx| {
                                app.copy_public_key(public_path.clone(), cx)
                            }),
                        )
                        .size(px(22.)),
                    )
                    .child(
                        icon_button(
                            format!("locate-key-{index}"),
                            Icon::Folder,
                            "在本机显示文件",
                            p,
                            cx.listener(move |_, _, _, cx| cx.reveal_path(&local_path)),
                        )
                        .size(px(22.)),
                    )
                    .child(icon_button(
                        format!("host-with-key-{index}"),
                        Icon::Plus,
                        "使用这把私钥添加 SSH 主机",
                        p,
                        cx.listener(move |app, _, _, cx| {
                            app.open_new_profile_modal(Some(ProtocolKind::Ssh));
                            app.draft.key_path = use_key.to_string_lossy().into_owned();
                            cx.notify();
                        }),
                    ));
                if self.settings.settings().ssh_keys.contains(&path) {
                    row = row.child(icon_button(
                        format!("unpin-key-{index}"),
                        Icon::Close,
                        "取消导入，保留原文件和使用它的连接",
                        p,
                        cx.listener(move |app, _, _, cx| {
                            let mut next = app.settings.clone();
                            next.settings_mut().ssh_keys.remove(&path);
                            match next.save() {
                                Ok(()) => {
                                    app.settings = next;
                                    app.management.local_keys.remove(&path);
                                    app.management.key_filter = None;
                                    app.refresh_local_keys(cx);
                                }
                                Err(e) => app.management.credential_error = Some(e.to_string()),
                            }
                            cx.notify();
                        }),
                    ));
                }
                cards = cards.child(row);
            }
            list = list.child(cards);
        }
        div()
            .id("keychain-page")
            .debug_selector(|| "keychain-page".into())
            .size_full()
            .flex()
            .flex_col()
            .child(list)
            .into_any_element()
    }
}

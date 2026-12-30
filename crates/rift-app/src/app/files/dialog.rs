use super::*;
use crate::app::workspace::glass;
use gpui::{Anchor, anchored};

fn item(
    name: impl Into<String>,
    glyph: Icon,
    label: impl Into<SharedString>,
    p: ThemePalette,
) -> gpui::Stateful<gpui::Div> {
    let name = name.into();
    let color = if matches!(glyph, Icon::Trash) {
        p.danger
    } else {
        p.text_primary
    };
    div()
        .id(SharedString::from(name.clone()))
        .debug_selector(move || name)
        .w_full()
        .h(px(31.))
        .flex_shrink_0()
        .px(px(9.))
        .flex()
        .items_center()
        .gap(px(9.))
        .text_size(px(12.))
        .text_color(color)
        .rounded(px(5.))
        .button_motion()
        .hover(move |s| s.bg(p.bg_elevated))
        .child(glyph.draw(15., color))
        .child(div().flex_1().min_w(px(0.)).truncate().child(label.into()))
}

fn section(title: &'static str, p: ThemePalette) -> gpui::Div {
    div()
        .pt(px(12.))
        .pb(px(6.))
        .px(px(9.))
        .text_size(px(11.))
        .text_color(p.text_muted)
        .child(title)
}

fn panel(p: ThemePalette) -> gpui::Stateful<gpui::Div> {
    div()
        .id("file-overlay-card")
        .debug_selector(|| "file-overlay-card".into())
        .flex()
        .flex_col()
        .text_size(px(13.))
        .bg(p.bg_surface)
        .rounded(px(10.))
        .border_1()
        .border_color(p.border)
        .shadow_lg()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

impl RiftApp {
    pub(super) fn render_locations(
        &self,
        side: Side,
        height: Option<Pixels>,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let popup = height.is_some();
        let wide = !popup && width >= 350.;
        let mut list = div()
            .id(SharedString::from(format!("file-locations-{side}-{popup}")))
            .flex()
            .flex_col()
            .min_h(px(0.))
            .overflow_y_scroll()
            .when_some(height, |s, h| {
                s.max_h((h - px(24.)).min(px(560.))).p(px(6.))
            })
            .when(!popup, |s| {
                s.w_full()
                    .max_w(px(500.))
                    .max_h(relative(1.))
                    .px(px(if wide { 24. } else { 10. }))
                    .when(
                        self.file_tools_inset(side) > 0.
                            && width < 500. + 2. * glass::TOOL_CLEARANCE,
                        |s| s.pr(px(glass::TOOL_CLEARANCE)),
                    )
                    .pt(px(10.))
                    .pb(px(54.))
                    .gap(px(3.))
            });
        if !popup {
            if let Some(message) = self.file_pane(side).and_then(|p| p.loading.as_ref()) {
                return div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(p.text_secondary)
                    .child(message.clone())
                    .when(self.pending_file_login(side), |row| {
                        row.gap(px(6.)).child(icon_button(
                            format!("cancel-file-login-{side}"),
                            Icon::Close,
                            "取消连接",
                            p,
                            cx.listener(move |app, _, _, cx| {
                                app.cancel_file_login(side);
                                cx.notify();
                            }),
                        ))
                    })
                    .into_any_element();
            }
            if let Some(send) = self.file_ui.pending_send.as_ref().filter(|s| {
                s.choosing && s.side == side && self.active_tab().is_some_and(|t| t.id == s.target)
            }) {
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .px(px(5.))
                        .gap(px(8.))
                        .pb(px(8.))
                        .child(Icon::Transfer.draw(15., p.text_secondary))
                        .child(
                            div()
                                .min_w(px(0.))
                                .flex_1()
                                .truncate()
                                .text_color(p.text_secondary)
                                .child(send.pick.label()),
                        )
                        .child(icon_button(
                            "cancel-pending-drop",
                            Icon::Close,
                            "取消发送",
                            p,
                            cx.listener(|app, _, _, cx| {
                                app.file_ui.pending_send = None;
                                cx.notify();
                            }),
                        )),
                );
            }
            list = list.child(
                div()
                    .px(px(5.))
                    .pb(px(14.))
                    .text_size(px(if wide { 17. } else { 14. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("选择位置"),
            );
        }
        let connect = item(format!("files-connect-{side}"), Icon::Flash, "输入地址", p).on_click(
            cx.listener(move |app, _, _, cx| app.begin_action(side, Action::Connect, cx)),
        );
        let local = item(format!("files-local-{side}"), Icon::Home, "本地文件", p).on_click(
            cx.listener(move |app, _, _, cx| {
                app.switch_pane(side, FilePane::local(LocalFs::user_home()), cx);
            }),
        );
        if wide {
            let button = |button: gpui::Stateful<gpui::Div>| {
                glass::surface(
                    button.flex_1().min_w(px(0.)).h(px(40.)).px(px(17.)),
                    p,
                    false,
                    0.12,
                )
            };
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .pb(px(6.))
                    .flex_shrink_0()
                    .child(button(local))
                    .child(button(connect)),
            );
        } else {
            list = list.child(local).child(connect);
        }
        let mut opened = false;
        let mut connected = std::collections::BTreeSet::new();
        for tab in &self.tabs {
            let Some(profile) = tab
                .source_profile
                .as_ref()
                .filter(|_| tab.ssh_session().is_some())
            else {
                continue;
            };
            if !opened {
                list = list.child(section("已连接", p));
                opened = true;
            }
            let source = tab.id;
            connected.insert(profile.id.clone());
            list = list.child(
                item(
                    format!("files-ssh-{side}-{source}"),
                    Icon::Server,
                    profile.name.clone(),
                    p,
                )
                .child(dot(p.success))
                .tooltip(hint(profile.endpoint_summary(), p))
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.dismiss_file_popup();
                    if let Some(id) = app.active_tab().map(|t| t.id) {
                        app.mount_ssh(id, side, source, cx);
                    }
                })),
            );
        }
        for tab in &self.tabs {
            let Some(files) = tab.files() else { continue };
            for (n, pane) in files.panes.iter().enumerate() {
                if pane.choose_server
                    || (self.active_tab().is_some_and(|t| t.id == tab.id) && n == side)
                {
                    continue;
                }
                let Some(profile) = pane.profile.clone() else {
                    continue;
                };
                if !connected.insert(profile.id.clone()) {
                    continue;
                }
                if !opened {
                    list = list.child(section("已连接", p));
                    opened = true;
                }
                let fs = pane.fs.clone();
                let login_ref = pane.ssh_session.clone();
                let link = pane.file_link.clone();
                let path = pane.current_path.clone();
                list = list.child(
                    item(
                        format!("files-session-{side}-{}-{n}", tab.id),
                        Icon::protocol(profile.kind()),
                        profile.name.clone(),
                        p,
                    )
                    .tooltip(hint(profile.endpoint_summary(), p))
                    .on_click(cx.listener(move |app, _, _, cx| {
                        let mut new = FilePane::new(fs.clone(), Some(profile.clone()));
                        new.ssh_session = login_ref.clone();
                        new.file_link = link.clone();
                        new.current_path = path.clone();
                        app.switch_pane(side, new, cx);
                    })),
                );
            }
        }
        let mut saved = false;
        for profile in self
            .store
            .profiles()
            .iter()
            .filter(|profile| !connected.contains(&profile.id))
            .cloned()
            .filter_map(as_storage_profile)
        {
            if !saved {
                list = list.child(section("已保存的连接", p));
                saved = true;
            }
            let name = profile.name.clone();
            let detail = profile.kind().short_label();
            list = list.child(
                item(
                    format!("files-saved-{side}-{}", profile.id),
                    Icon::protocol(profile.kind()),
                    name,
                    p,
                )
                .child(
                    div()
                        .text_color(p.text_muted)
                        .text_size(px(11.))
                        .child(detail),
                )
                .tooltip(hint(profile.endpoint_summary(), p))
                .on_click(
                    cx.listener(move |app, _, _, cx| app.choose_profile(side, profile.clone(), cx)),
                ),
            );
        }
        list = list.child(section("新建连接", p));
        let mut create = div()
            .flex()
            .flex_shrink_0()
            .when(wide, |s| s.gap(px(6.)))
            .when(!wide, |s| s.flex_col());
        for (kind, label) in [
            (ProtocolKind::Ssh, "SSH 主机"),
            (ProtocolKind::Smb, "SMB 共享"),
            (ProtocolKind::S3, "S3 存储桶"),
        ] {
            create = create.child(
                item(
                    format!("files-new-{side}-{}", kind.scheme()),
                    Icon::protocol(kind),
                    if wide { kind.short_label() } else { label },
                    p,
                )
                .when(wide, |s| {
                    s.flex_1()
                        .min_w(px(0.))
                        .rounded(px(9.))
                        .h(px(36.))
                        .bg(p.text_primary.opacity(0.035))
                })
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.dismiss_file_popup();
                    app.open_new_profile_modal(Some(kind));
                    cx.notify();
                })),
            );
        }
        let list = list.child(create);
        if popup {
            return list.into_any_element();
        }
        div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(self.present(list, ("locations-in", side), 10., cx))
            .into_any_element()
    }

    fn file_actions(
        &self,
        side: Side,
        folder: &Option<String>,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(pane) = self.file_pane(side) else {
            return div().into_any_element();
        };
        let mut menu = div()
            .id("files-options")
            .p(px(5.))
            .max_h(px(405.))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        let folder = folder.clone();
        let paste_label = if folder.is_some() {
            "粘贴到文件夹"
        } else {
            "粘贴"
        };
        let shortcut = |key: &str| {
            if cfg!(target_os = "macos") {
                format!("⌘{key}")
            } else {
                format!("Ctrl+{key}")
            }
        };
        if pane.selected_count() > 0 {
            menu = menu
                .child(
                    item("file-copy", Icon::Copy, "复制", p)
                        .child(div().text_color(p.text_muted).child(shortcut("C")))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.set_file_clipboard(side, false, cx)
                        })),
                )
                .child(
                    item("file-cut", Icon::Cut, "剪切", p)
                        .child(div().text_color(p.text_muted).child(shortcut("X")))
                        .on_click(
                            cx.listener(move |app, _, _, cx| {
                                app.set_file_clipboard(side, true, cx)
                            }),
                        ),
                );
        }
        menu = menu
            .child(
                item("file-paste", Icon::Paste, paste_label, p)
                    .when(folder.is_none(), |row| {
                        row.child(div().text_color(p.text_muted).child(shortcut("V")))
                    })
                    .on_click(cx.listener(move |app, _, _, cx| {
                        app.paste_file_clipboard(side, folder.clone(), cx)
                    })),
            )
            .child(div().h(px(1.)).bg(p.border).my(px(4.)));
        if let Some(selected) = pane.selected_entry() {
            let entry = selected.clone();
            let edit = entry.kind == FileKind::File && pane.fs.protocol() == ProtocolKind::Sftp;
            if edit {
                let file = entry.clone();
                menu = menu.child(
                    item("file-edit-remote", Icon::Edit, "用本地编辑器打开", p).on_click(
                        cx.listener(move |app, _, _, cx| {
                            app.dismiss_file_popup();
                            app.open_item(side, file.clone(), cx);
                        }),
                    ),
                );
            }
            menu = menu.child(
                item(
                    "file-open",
                    Icon::Eye,
                    if entry.kind.is_container() {
                        "打开文件夹"
                    } else {
                        "预览文件"
                    },
                    p,
                )
                .on_click(cx.listener(move |app, _, _, cx| {
                    app.dismiss_file_popup();
                    if edit {
                        app.select_file(side, &entry, gpui::Modifiers::none());
                        app.preview_active_file_async(entry.clone(), cx);
                    } else {
                        app.open_item(side, entry.clone(), cx);
                    }
                })),
            );
        }
        if pane.selected_count() > 0 {
            if self
                .active_tab()
                .is_some_and(|t| matches!(t.kind, TabKind::FileBrowser { .. }))
                && self.file_pane(1 - side).is_some_and(|p| !p.choose_server)
            {
                menu = menu.child(
                    item(
                        "file-copy-other",
                        Icon::Transfer,
                        if side == LEFT {
                            "复制到右侧"
                        } else {
                            "复制到左侧"
                        },
                        p,
                    )
                    .on_click(cx.listener(move |app, _, _, cx| app.copy_selected(side, cx))),
                );
            }
            let copy_label = if pane.selected_count() == 1 {
                "复制路径".to_owned()
            } else {
                format!("复制 {} 项路径", pane.selected_count())
            };
            menu = menu.child(item("file-copy-path", Icon::Copy, copy_label, p).on_click(
                cx.listener(move |app, _, _, cx| {
                    app.copy_file_paths(side, cx);
                    app.dismiss_file_popup();
                    cx.notify();
                }),
            ));
            if pane.selected_count() == 1 {
                for (action, name, icon, title) in [
                    (Action::Rename, "file-rename", Icon::Edit, "重命名"),
                    (
                        Action::Delete,
                        "file-delete",
                        Icon::Trash,
                        if pane.fs.protocol() == ProtocolKind::LocalTerminal {
                            rift_desktop::TRASH_LABEL
                        } else {
                            "永久删除…"
                        },
                    ),
                ] {
                    menu = menu.child(item(name, icon, title, p).on_click(
                        cx.listener(move |app, _, _, cx| app.begin_action(side, action, cx)),
                    ));
                }
            }
            menu = menu.child(div().h(px(1.)).bg(p.border).my(px(4.)));
        }
        menu.child(
            item("file-new-dir", Icon::FolderAdd, "新建文件夹", p).on_click(
                cx.listener(move |app, _, _, cx| app.begin_action(side, Action::Create, cx)),
            ),
        )
        .child(
            item("file-go-path", Icon::Swap, "前往路径", p)
                .on_click(cx.listener(move |app, _, _, cx| app.edit_path(side, cx))),
        )
        .child(
            item(
                "file-hidden",
                Icon::Eye,
                if pane.show_hidden {
                    "隐藏点文件"
                } else {
                    "显示点文件"
                },
                p,
            )
            .on_click(cx.listener(move |app, _, _, cx| {
                app.dismiss_file_popup();
                if let Some(p) = app.file_pane_mut(side) {
                    p.show_hidden = !p.show_hidden;
                    p.retain_visible_selection();
                }
                cx.notify();
            })),
        )
        .into_any_element()
    }

    pub(in crate::app) fn render_file_overlay(
        &self,
        height: Pixels,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let tab = self.active_tab()?;
        let auth = self.file_ui.auth.get(&tab.id);
        let popup = self.file_ui.popup.as_ref();
        if popup.is_none() && auth.is_none() {
            return None;
        }
        let overlay = div()
            .id("files-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|app, _, _, cx| {
                    app.dismiss_file_popup();
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|app, _, _, cx| {
                    app.dismiss_file_popup();
                    cx.stop_propagation();
                    cx.notify();
                }),
            );
        if auth.is_none() {
            match popup? {
                Popup::Locations(side, pos) => {
                    return Some(
                        overlay
                            .child(
                                anchored()
                                    .position(*pos)
                                    .anchor(Anchor::TopLeft)
                                    .snap_to_window_with_margin(px(8.))
                                    .child(self.present(
                                        panel(p).w(px(256.)).child(self.render_locations(
                                            *side,
                                            Some(height),
                                            256.,
                                            p,
                                            cx,
                                        )),
                                        "locations-popup-in",
                                        -4.,
                                        cx,
                                    )),
                            )
                            .into_any_element(),
                    );
                }
                Popup::Actions(side, pos, folder) => {
                    return Some(
                        overlay
                            .child(
                                anchored()
                                    .position(*pos)
                                    .anchor(Anchor::TopRight)
                                    .snap_to_window_with_margin(px(8.))
                                    .child(
                                        self.present(
                                            panel(p)
                                                .w(px(200.))
                                                .max_h(height - px(16.))
                                                .child(self.file_actions(*side, folder, p, cx)),
                                            "file-menu-in",
                                            -4.,
                                            cx,
                                        ),
                                    ),
                            )
                            .into_any_element(),
                    );
                }
                _ => (),
            }
        }
        let overlay = overlay
            .bg(gpui::rgba(0x06091687))
            .flex()
            .items_center()
            .justify_center()
            .px(px(16.))
            .py(px(12.));
        let mut card = panel(p)
            .w(px(424.))
            .max_w_full()
            .max_h_full()
            .p(px(18.))
            .gap(px(12.))
            .overflow_y_scroll();
        let title = |s: &'static str| {
            div()
                .text_size(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(s)
        };
        let mut destructive = false;
        let button;
        if let Some(a) = auth {
            let kind = a.profile.kind();
            let peer = a.ssh.as_ref().and_then(|s| s.host_challenge());
            let host_question = a.ssh.is_none()
                || peer.is_some()
                || a.auth.trusted_fingerprint.starts_with("SHA256:");
            card = card
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .child(view::profile_icon(kind, p))
                        .child(title(if a.confirm_key {
                            if host_question {
                                "核对 SSH 主机指纹"
                            } else {
                                "确认 SSH 操作"
                            }
                        } else {
                            "连接认证"
                        })),
                )
                .child(
                    div().text_size(px(12.)).text_color(p.text_secondary).child(
                        if a.ssh
                            .as_ref()
                            .is_some_and(|prompt| prompt.gateway.is_some())
                        {
                            format!(
                                "跳板机「{}」  ·  {}",
                                a.profile.name,
                                a.profile.endpoint_summary()
                            )
                        } else {
                            peer.map(|peer| format!("SSH 主机  {peer}"))
                                .unwrap_or_else(|| a.profile.endpoint_summary())
                        },
                    ),
                );
            if a.confirm_key {
                card = card
                    .child(div().text_size(px(12.)).text_color(p.warning).child(
                        if !host_question {
                            "请核对以下 SSH 请求后再继续。"
                        } else if a.ssh.is_some() {
                            "请核对主机指纹，确认后由 Rift 在本机记住。"
                        } else {
                            "首次连接，请与服务器管理员核对指纹。此次确认仅用于当前连接。"
                        },
                    ))
                    .child(
                        div()
                            .p(px(9.))
                            .rounded(px(5.))
                            .bg(p.bg_input)
                            .text_size(px(12.))
                            .child(a.auth.trusted_fingerprint.clone()),
                    );
                button = "确认并连接";
            } else {
                if let Some(methods) = a.methods() {
                    card = card.child(self.ssh_login_options(tab.id, a, methods, p, cx));
                } else {
                    card = card.child(
                        div()
                            .text_size(px(12.))
                            .text_color(p.text_secondary)
                            .child(a.message.clone()),
                    );
                }
                if let ConnectionConfig::S3(config) = &a.profile.config {
                    if config
                        .endpoint
                        .as_deref()
                        .is_some_and(rift_core::S3Config::endpoint_requires_path_style)
                    {
                        card = card.child(
                            div()
                                .id("s3-auto-path")
                                .debug_selector(|| "s3-auto-path".into())
                                .text_size(px(12.))
                                .text_color(p.text_secondary)
                                .child(format!("自动路径样式  ·  区域 {}", config.region)),
                        );
                    }
                    card = card.child(self.render_col_input_box(
                        "file-auth-id",
                        FocusedTarget::AuthId,
                        &a.auth.username,
                        "访问密钥 ID",
                        p,
                        cx,
                    ));
                }
                if a.needs_secret() {
                    let placeholder = if a.key_picker.is_some()
                        || a.ssh.as_ref().is_some_and(|s| s.passphrase)
                    {
                        "私钥口令"
                    } else if a.methods().is_some() {
                        "SSH 登录密码"
                    } else if a.ssh.is_some() {
                        "验证信息"
                    } else if kind == ProtocolKind::S3 {
                        "访问密钥"
                    } else if matches!(&a.profile.config,ConnectionConfig::Sftp(s) if matches!(s.auth,rift_core::SshAuth::PrivateKey{..}))
                    {
                        "私钥口令"
                    } else {
                        "登录密码"
                    };
                    card = card.child(self.render_col_input_box(
                        "file-auth-secret",
                        FocusedTarget::AuthSecret,
                        &a.auth.password,
                        placeholder,
                        p,
                        cx,
                    ));
                }
                if kind == ProtocolKind::S3 {
                    card = card.child(self.render_col_input_box(
                        "file-auth-token",
                        FocusedTarget::AuthToken,
                        &a.auth.token,
                        "会话令牌（可选）",
                        p,
                        cx,
                    ));
                    if let ConnectionConfig::S3(c) = &a.profile.config
                        && !c.use_tls
                    {
                        card = card.child(
                            div()
                                .text_color(p.warning)
                                .text_size(px(12.))
                                .child("该服务使用 HTTP，传输内容未加密。"),
                        );
                    }
                }
                let save_key = a.key_picker.is_some()
                    && self.store.get(&a.profile.id) == Some(&a.profile)
                    && a.key_picker.as_ref().is_some_and(|k| k.selected.is_some())
                    && (a.needs_secret() || a.key_error().is_none());
                if save_key || (a.key_picker.is_none() && a.ssh.as_ref().is_none_or(|s| s.can_save))
                {
                    let remember = a.key_picker.as_ref().map_or(a.remember, |k| k.remember);
                    let id = if save_key {
                        "ssh-remember-key"
                    } else {
                        "remember-credentials"
                    };
                    let tab_id = tab.id;
                    card = card.child(
                        div()
                            .id(id)
                            .debug_selector(move || id.into())
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .button_motion()
                            .py(px(3.))
                            .on_click(cx.listener(move |app, _, _, cx| {
                                if let Some(prompt) = app.file_ui.auth.get_mut(&tab_id) {
                                    if let Some(picker) = &mut prompt.key_picker {
                                        picker.remember = !picker.remember;
                                    } else {
                                        prompt.remember = !prompt.remember;
                                    }
                                }
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .size(px(15.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(if remember { p.accent } else { p.text_muted })
                                    .when(remember, |s| {
                                        s.bg(p.accent)
                                            .child(Icon::Check.draw(12., p.text_on_accent))
                                    }),
                            )
                            .child(div().text_size(px(12.)).text_color(p.text_secondary).child(
                                if !save_key {
                                    format!("加密保存到{}", rift_desktop::STORE_NAME)
                                } else if a.needs_secret() {
                                    format!("记住此密钥，口令保存到{}", rift_desktop::STORE_NAME)
                                } else {
                                    "此连接下次使用这把密钥".into()
                                },
                            )),
                    );
                }
                button = "连接";
            }
        } else {
            match *popup? {
                Popup::Paths(ref draft) => {
                    button = if draft.destination.is_some() {
                        "发送"
                    } else {
                        "打开"
                    };
                    card = card.w(px(466.)).child(self.send_details(draft, p, cx));
                }
                Popup::Preview(ref preview) => {
                    let (parent, name) = preview
                        .path
                        .rsplit_once(['/', '\\'])
                        .map_or(("", preview.path.as_str()), |(base, leaf)| {
                            (if base.is_empty() { "/" } else { base }, leaf)
                        });
                    let label = name.to_owned();
                    return Some(
                        overlay
                            .child(
                                panel(p)
                                    .w(px(760.))
                                    .h(relative(0.83))
                                    .max_w_full()
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .flex()
                                            .p(px(12.))
                                            .items_center()
                                            .gap(px(10.))
                                            .child(Icon::File.draw(17., p.accent))
                                            .child(
                                                div()
                                                    .id("file-preview-title")
                                                    .min_w(px(0.))
                                                    .flex_1()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.))
                                                    .tooltip(hint(preview.path.clone(), p))
                                                    .child(
                                                        div()
                                                            .truncate()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_size(px(14.))
                                                            .debug_selector(move || {
                                                                format!("preview-name-{label}")
                                                            })
                                                            .child(name.to_owned()),
                                                    )
                                                    .when(!parent.is_empty(), |s| {
                                                        s.child(
                                                            div()
                                                                .text_color(p.text_muted)
                                                                .text_size(px(11.))
                                                                .line_height(px(16.))
                                                                .truncate()
                                                                .child(parent.to_owned()),
                                                        )
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(p.text_muted)
                                                    .child(format_bytes(preview.size)),
                                            )
                                            .child(icon_button(
                                                "file-preview-close",
                                                Icon::Close,
                                                "关闭",
                                                p,
                                                cx.listener(|app, _, _, cx| {
                                                    app.dismiss_file_popup();
                                                    cx.notify();
                                                }),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .id("file-preview-content")
                                            .debug_selector(|| "file-preview-content".into())
                                            .flex_1()
                                            .min_h(px(0.))
                                            .overflow_scroll()
                                            .bg(p.bg_terminal)
                                            .font_family(self.resolved_terminal_font.clone())
                                            .p(px(16.))
                                            .whitespace_nowrap()
                                            .child(preview.body.clone()),
                                    ),
                            )
                            .into_any_element(),
                    );
                }
                Popup::Dialog(side, action) => {
                    let pane = self.file_pane(side)?;
                    let (name, confirm, placeholder) = match action {
                        Action::Connect => ("快速连接", "连接", "ssh://用户@主机"),
                        Action::Create => ("新建文件夹", "创建", "文件夹名称"),
                        Action::Rename => ("重命名", "保存", "新名称"),
                        Action::Delete => ("永久删除此项目？", "永久删除", ""),
                    };
                    card = card.child(title(name));
                    button = confirm;
                    if action == Action::Delete {
                        destructive = true;
                        let path = pane.selected_entry()?.path.clone();
                        card = card.child(div().text_color(p.text_secondary).child(format!(
                            "{}  ·  {}",
                            pane_label_for_dialog(pane),
                            path
                        )));
                    } else {
                        let target = if action == Action::Connect {
                            FocusedTarget::FileAddress
                        } else {
                            FocusedTarget::FileName
                        };
                        card = card.child(self.render_col_input_box(
                            "file-action-input",
                            target,
                            &self.file_ui.input,
                            placeholder,
                            p,
                            cx,
                        ));
                        if action == Action::Connect {
                            card = card.child(
                                div()
                                    .text_color(p.text_muted)
                                    .text_size(px(12.))
                                    .child("支持 SSH、SMB 和 S3，可直接输入 用户名@主机。"),
                            );
                        }
                    }
                }
                _ => return None,
            }
        }
        if let Some(err) = &self.file_ui.error {
            card = card.child(
                div()
                    .text_size(px(12.))
                    .text_color(p.danger)
                    .child(err.clone()),
            );
        }
        let mut accent = p;
        if destructive {
            accent.accent = p.danger;
            accent.border_focus = p.danger;
        }
        let buttons = div()
            .flex()
            .justify_end()
            .items_center()
            .gap(px(8.))
            .flex_shrink_0()
            .when(auth.is_some_and(AuthPrompt::can_retry_vault), |buttons| {
                let id = tab.id;
                buttons
                    .child(action_button(
                        "file-auth-retry-vault",
                        if cfg!(target_os = "macos") {
                            "重新读取钥匙串"
                        } else {
                            "重新读取凭据"
                        },
                        false,
                        p,
                        cx.listener(move |app, _, _, cx| {
                            if app.active_tab().is_some_and(|tab| tab.id == id)
                                && app
                                    .file_ui
                                    .auth
                                    .get(&id)
                                    .is_some_and(AuthPrompt::can_retry_vault)
                                && let Some(prompt) = app.file_ui.auth.remove(&id)
                            {
                                app.dismiss_file_popup();
                                app.connect_files_using(
                                    id,
                                    prompt.side,
                                    prompt.profile,
                                    FileLogin::Storage(prompt.auth, prompt.remember),
                                    cx,
                                );
                            }
                        }),
                    ))
                    .child(div().flex_1())
            })
            .child(action_button(
                "file-action-cancel",
                "取消",
                false,
                p,
                cx.listener(|app, _, _, cx| {
                    app.dismiss_file_popup();
                    cx.notify();
                }),
            ))
            .child(action_button(
                "file-action-confirm",
                button,
                true,
                accent,
                cx.listener(|app, _, _, cx| app.submit_file_dialog(cx)),
            ));
        Some(
            overlay
                .child(self.present(card.child(buttons), "file-dialog-in", 8., cx))
                .into_any_element(),
        )
    }
}

fn pane_label_for_dialog(pane: &FilePane) -> String {
    pane.profile
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "本地".into())
}

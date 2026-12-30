//! One short-lived, read-only disclosure. It never enters a form, search index,
//! terminal, status message or clipboard.
use super::*;
use rift_desktop::CredentialVault;
use zeroize::Zeroizing;

const VISIBLE_FOR: Duration = Duration::from_secs(15);
type Fields = Vec<(&'static str, Zeroizing<String>)>;

pub(super) struct Revealed {
    key: LoginKey,
    query: String,
    personal: bool,
    fields: Option<Result<Fields, String>>,
    scroll_into_view: std::cell::Cell<bool>,
    // Dropping the card cancels the pending read/timeout, including when the
    // same item is closed and reopened before the system keychain responds.
    _task: gpui::Task<()>,
}

fn read_fields(
    vault: &CredentialVault,
    key: &LoginKey,
    profile: Option<&ConnectionProfile>,
    kind: ProtocolKind,
) -> Result<Fields, String> {
    if let Some(p) = profile
        && LoginKey::for_profile(p).as_ref() != Some(key)
    {
        return Err("连接已更改，请刷新凭据".into());
    }
    let mut fields = Vec::new();
    match profile {
        Some(profile) if profile.kind() == ProtocolKind::Ssh => {
            for (label, slot) in [
                ("登录密码", LoginKey::ssh_password(profile)),
                ("私钥口令", LoginKey::ssh_passphrase(profile)),
            ] {
                if let Some(slot) = slot
                    && let Some(value) = vault.read_password(&slot)?
                {
                    fields.push((label, value));
                }
            }
        }
        _ if kind == ProtocolKind::S3 => {
            if let Some(auth) = vault.load(key)? {
                for (label, value) in [
                    ("访问密钥 ID", auth.username),
                    ("访问密钥", auth.password),
                    ("会话令牌", auth.token),
                ] {
                    if !value.is_empty() {
                        fields.push((label, Zeroizing::new(value)));
                    }
                }
            }
        }
        _ => {
            let passphrase = matches!(profile.map(|p| &p.config), Some(ConnectionConfig::Sftp(s))
                if matches!(s.auth, rift_core::SshAuth::PrivateKey { .. }));
            if let Some(value) = vault.read_password(key)? {
                fields.push((
                    if passphrase {
                        "私钥口令"
                    } else {
                        "登录密码"
                    },
                    value,
                ));
            }
        }
    }
    if fields.is_empty() {
        return Err("未找到已保存的凭据".into());
    }
    Ok(fields)
}

impl RiftApp {
    pub(in crate::app) fn hide_credential(&mut self) -> bool {
        let preview = self.management.key_preview.take().is_some();
        self.management.revealed.take().is_some() || preview
    }

    pub(super) fn sync_credential_visibility(&mut self) {
        if let Some(preview) = &self.management.key_preview
            && (!self.showing_credentials()
                || self.show_new_profile_modal
                || self.ui.menu_open()
                || self.management.remove_identity.is_some()
                || preview.query != self.management.credential_query)
        {
            self.management.key_preview = None;
        }
        let Some(r) = &self.management.revealed else {
            return;
        };
        let visible = if r.personal {
            self.personal_is_saved(&r.key)
                && self.host_form.picker.is_none()
                && !self.host_form.saving
                && self.management.forgetting.is_none()
        } else {
            self.showing_credentials()
                && !self.show_new_profile_modal
                && !self.ui.menu_open()
                && self.management.remove_identity.is_none()
                && r.query == self.management.credential_query
        };
        if !visible {
            self.hide_credential();
        }
    }

    fn toggle_credential(
        &mut self,
        key: LoginKey,
        profile: Option<ConnectionProfile>,
        kind: ProtocolKind,
        cx: &mut Context<Self>,
    ) {
        self.management.key_preview = None;
        let previous = self.management.revealed.take();
        cx.notify();
        let personal = profile.is_some();
        if previous.is_some_and(|r| r.key == key)
            || (personal && !self.personal_is_saved(&key))
            || (!personal && (!self.showing_credentials() || self.show_new_profile_modal))
        {
            return;
        }
        self.management.forgetting = None;
        self.management.remove_identity = None;
        let vault = self.vault.clone();
        let lookup = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { read_fields(&vault, &lookup, profile.as_ref(), kind) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(reveal) = app.management.revealed.as_mut() {
                    reveal.fields = Some(result);
                    cx.notify();
                }
            });
            cx.background_executor().timer(VISIBLE_FOR).await;
            let _ = this.update(cx, |app, cx| {
                app.hide_credential();
                cx.notify();
            });
        });
        self.management.revealed = Some(Revealed {
            key,
            personal,
            query: self.management.credential_query.clone(),
            fields: None,
            scroll_into_view: std::cell::Cell::new(true),
            _task: task,
        });
    }

    fn revealed(&self, key: &LoginKey) -> Option<&Revealed> {
        self.management.revealed.as_ref().filter(|r| r.key == *key)
    }

    pub(super) fn credential_eye(
        &self,
        id: String,
        key: &LoginKey,
        profile: Option<&ConnectionProfile>,
        kind: ProtocolKind,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let visible = self.revealed(key).is_some();
        let key = key.clone();
        let profile = profile.cloned();
        icon_button(
            id,
            if visible { Icon::EyeOff } else { Icon::Eye },
            if visible {
                "隐藏凭据"
            } else if kind == ProtocolKind::S3 {
                "查看访问密钥 · 15 秒后隐藏"
            } else {
                "查看密码 · 15 秒后隐藏"
            },
            p,
            cx.listener(move |app, _, _, cx| {
                app.toggle_credential(key.clone(), profile.clone(), kind, cx)
            }),
        )
        .size(px(25.))
        .when(visible, |s| s.bg(p.accent_soft))
    }

    pub(super) fn credential_card(
        &self,
        row: gpui::Div,
        key: &LoginKey,
        width: f32,
        p: ThemePalette,
    ) -> gpui::Div {
        let open = self.revealed(key);
        let surface = div()
            .flex()
            .flex_col()
            .w(px(width))
            .flex_shrink_0()
            .rounded(px(10.))
            .border_1()
            .border_color(if open.is_some() {
                p.border_focus
            } else {
                p.border
            })
            .bg(p.bg_surface)
            .child(row);
        self.with_credential_details(surface, key, p, &self.management.credential_scroll)
    }

    pub(super) fn with_credential_details(
        &self,
        surface: gpui::Div,
        key: &LoginKey,
        p: ThemePalette,
        scroll: &gpui::ScrollHandle,
    ) -> gpui::Div {
        let Some(reveal) = self.revealed(key) else {
            return surface;
        };
        let mut details = div()
            .debug_selector(|| "credential-revealed".into())
            .flex()
            .flex_col()
            .flex_shrink_0()
            .when(!reveal.personal, |s| s.mx(px(10.)).mb(px(10.)))
            .when(reveal.personal, |s| s.mt(px(5.)))
            .p(px(10.))
            .gap(px(8.))
            .rounded(px(6.))
            .bg(p.bg_window)
            .text_color(p.text_muted)
            .text_size(px(11.5));
        match &reveal.fields {
            None => details = details.child("正在读取…"),
            Some(Err(error)) => details = details.text_color(p.danger).child(error.clone()),
            Some(Ok(fields)) => {
                for (name, value) in fields {
                    details = details.child(
                        div().flex().flex_col().gap(px(3.)).child(*name).child(
                            div()
                                .font_family("JetBrains Mono")
                                .font_features(gpui::FontFeatures::disable_ligatures())
                                .text_size(px(13.))
                                .line_height(px(18.))
                                .text_color(p.text_primary)
                                .whitespace_normal()
                                .child(SharedString::from(value.as_str())),
                        ),
                    );
                }
            }
        }
        let surface = surface.child(details);
        if reveal.fields.is_none() || !reveal.scroll_into_view.replace(false) {
            return surface;
        }
        // Move only as far as needed on first disclosure. For a long session
        // token, keep the card header and its hide button in view.
        let scroll = scroll.clone();
        surface.on_children_prepainted(move |children, window, _| {
            let [header, body] = children.as_slice() else {
                return;
            };
            let viewport = scroll.bounds();
            let overflow = body.bottom() + px(12.) - viewport.bottom();
            let room = header.top() - viewport.top() - px(2.);
            let adjustment = overflow.max(px(0.)).min(room);
            if adjustment != px(0.) {
                let mut offset = scroll.offset();
                offset.y = (offset.y - adjustment).clamp(-scroll.max_offset().y, px(0.));
                scroll.set_offset(offset);
                window.request_animation_frame();
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
    use rift_core::{LoginIdentity, SessionAuth, SshAuth};

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let area = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"));
        cx.simulate_click(area.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn fixture(cx: &mut Context<RiftApp>) -> RiftApp {
        let mut store = ProfileStore::new_in_memory();
        for (id, uri) in [
            ("node", "ssh://user@host.example"),
            (
                "bucket",
                "s3://example-bucket?endpoint=https://example.invalid",
            ),
            ("unsaved", "smb://example.invalid/share"),
        ] {
            let mut p = parse_quick_uri(uri).unwrap();
            p.id = id.into();
            if let ConnectionConfig::Ssh(config) = &mut p.config {
                config.auth = SshAuth::PrivateKey {
                    key_path: "/nonexistent/fixture".into(),
                    has_passphrase: true,
                };
            }
            store.add(p).unwrap();
        }
        let mut app = RiftApp::new(store, cx);
        let ssh = app.store.get("node").unwrap();
        for (slot, value) in [
            (LoginKey::ssh_password(ssh).unwrap(), "example-password"),
            (LoginKey::ssh_passphrase(ssh).unwrap(), "example-passphrase"),
            (LoginKey::identity("id"), "identity-only-test"),
        ] {
            app.vault.set_password(&slot, value).unwrap();
        }
        app.settings
            .settings_mut()
            .login_identities
            .push(LoginIdentity {
                protocol: ProtocolKind::Ssh,
                id: "id".into(),
                name: "测试身份".into(),
                username: "user".into(),
                key_path: None,
                has_password: true,
            });
        let key = LoginKey::for_profile(app.store.get("bucket").unwrap()).unwrap();
        app.vault
            .save(
                &key,
                &SessionAuth {
                    username: "example-id".into(),
                    password: "example-secret".into(),
                    token: "example-token".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        app
    }

    fn expect_fields(app: &RiftApp, wanted: &[(&str, &str)]) {
        let reveal = app.management.revealed.as_ref().unwrap();
        let rows = reveal.fields.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(rows.len(), wanted.len());
        for ((label, value), (name, expected)) in rows.iter().zip(wanted) {
            assert_eq!(label, name);
            assert!(value.as_str() == *expected);
            assert!(!app.status_message().contains(*expected));
            assert!(!app.management.credential_query.contains(*expected));
        }
    }

    #[gpui::test]
    fn ssh_cards_show_details_without_filtering_and_hide_private_material(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let path = rift_desktop::generate_key(temp.path(), "demo", "").unwrap();
        let public = rift_desktop::read_public_key(&path).unwrap();
        let (view, cx) = cx.add_window_view(|w, cx| {
            let mut app = fixture(cx);
            app.settings.settings_mut().ssh_keys.insert(path.clone());
            w.focus(&app.focus_handle, cx);
            app
        });
        cx.update(|window, _| window.activate_window());
        cx.simulate_resize(size(px(1180.), px(735.)));
        cx.run_until_parked();
        click(cx, "library-credentials");
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("keep".into())));
        click(cx, "identity-key-0");
        for control in [
            "identity-use-id",
            "ssh-key-details",
            "ssh-key-fingerprint",
            "ssh-key-public",
            "ssh-key-eye",
        ] {
            assert!(cx.debug_bounds(control).is_some(), "{control}");
        }
        assert!(cx.debug_bounds("ssh-key-private").is_none());
        click(cx, "ssh-key-eye");
        assert!(cx.debug_bounds("ssh-key-private").is_some());
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
            "keep"
        );
        cx.executor().advance_clock(Duration::from_secs(16));
        cx.run_until_parked();
        assert!(cx.debug_bounds("ssh-key-private").is_none());
        click(cx, "ssh-key-eye");
        assert!(cx.debug_bounds("ssh-key-private").is_some());
        cx.update(|window, _| assert!(window.is_window_active()));
        cx.deactivate_window();
        cx.update(|window, _| assert!(!window.is_window_active()));
        cx.run_until_parked();
        assert!(view.read_with(cx, |app, _| app.management.key_preview.is_none()));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(cx.debug_bounds("ssh-key-details").is_none());
        click(cx, "copy-key-0");
        assert!(cx.debug_bounds("ssh-key-details").is_none());
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
            public
        );
        click(cx, "identity-key-0");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("ssh-key-details").is_none());
        assert!(cx.debug_bounds("keychain-keys").is_some());
        view.read_with(cx, |app, _| {
            assert!(app.management.key_preview.is_none());
            assert!(!app.status_message().contains("PRIVATE KEY"));
        });
    }

    #[gpui::test]
    fn connection_secrets_belong_to_their_own_editors(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = fixture(cx);
            window.focus(&app.focus_handle, cx);
            app
        });
        cx.simulate_resize(size(px(1260.), px(780.)));
        cx.run_until_parked();
        click(cx, "library-credentials");
        for id in [
            "keychain-credentials",
            "credential-details-node",
            "credential-reveal-bucket",
            "identity-key-0",
        ] {
            assert!(cx.debug_bounds(id).is_none(), "{id}");
        }
        click(cx, "identity-reveal-id");
        view.read_with(cx, |app, _| {
            expect_fields(app, &[("登录密码", "identity-only-test")])
        });
        click(cx, "identity-reveal-id");
        assert!(cx.debug_bounds("credential-revealed").is_none());
        click(cx, "identity-reveal-id");
        click(cx, "credential-search");
        cx.simulate_input("identity-only-test");
        cx.run_until_parked();
        assert!(cx.debug_bounds("credential-revealed").is_none());
        assert!(cx.debug_bounds("identity-reveal-id").is_none());
        click(cx, "library-connections");
        click(cx, "profile-more-node");
        click(cx, "edit-node");
        assert!(cx.debug_bounds("credential-revealed").is_none());
        let node = cx.debug_bounds("credential-reveal-node").unwrap();
        click(cx, "credential-reveal-node");
        view.read_with(cx, |app, _| {
            expect_fields(
                app,
                &[
                    ("登录密码", "example-password"),
                    ("私钥口令", "example-passphrase"),
                ],
            );
        });
        assert!(cx.debug_bounds("credential-revealed").unwrap().top() > node.bottom());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("credential-revealed").is_none());
        assert!(cx.debug_bounds("new-profile-modal-card").is_some());
        click(cx, "credential-reveal-node");
        click(cx, "credential-forget-node");
        assert!(cx.debug_bounds("credential-revealed").is_none());
        click(cx, "credential-cancel-node");
        click(cx, "credential-reveal-node");
        click(cx, "modal-host");
        cx.simulate_input("other");
        cx.run_until_parked();
        assert!(cx.debug_bounds("credential-revealed").is_none());
        assert!(cx.debug_bounds("credential-reveal-node").is_none());
        click(cx, "modal-cancel");
        click(cx, "profile-more-bucket");
        click(cx, "edit-bucket");
        click(cx, "credential-reveal-bucket");
        cx.executor().advance_clock(Duration::from_secs(14));
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            expect_fields(
                app,
                &[
                    ("访问密钥 ID", "example-id"),
                    ("访问密钥", "example-secret"),
                    ("会话令牌", "example-token"),
                ],
            );
        });
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("credential-revealed").is_none());
        click(cx, "credential-forget-bucket");
        click(cx, "credential-confirm-bucket");
        assert!(cx.debug_bounds("credential-reveal-bucket").is_none());
        view.read_with(cx, |app, _| {
            assert!(
                !app.vault
                    .contains_profile(app.store.get("bucket").unwrap())
                    .unwrap()
            );
            assert!(
                app.vault
                    .contains_profile(app.store.get("node").unwrap())
                    .unwrap()
            );
        });
        click(cx, "modal-cancel");
        click(cx, "profile-more-unsaved");
        click(cx, "edit-unsaved");
        assert!(cx.debug_bounds("credential-reveal-unsaved").is_none());
    }

    #[gpui::test]
    fn hiding_cancels_pending_reads_and_deactivation_masks_passwords(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = fixture(cx);
            window.focus(&app.focus_handle, cx);
            app
        });
        cx.simulate_resize(size(px(1260.), px(780.)));
        cx.update(|window, _| window.activate_window());
        view.update(cx, |app, cx| {
            app.open_edit_profile("node");
            cx.notify()
        });
        cx.run_until_parked();
        view.update(cx, |app, cx| {
            let p = app.store.get("node").unwrap().clone();
            app.toggle_credential(
                LoginKey::for_profile(&p).unwrap(),
                Some(p),
                ProtocolKind::Ssh,
                cx,
            );
            assert!(app.management.revealed.is_some());
            app.close_new_profile_modal();
            app.open_edit_profile("bucket");
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("credential-revealed").is_none());
        click(cx, "credential-reveal-bucket");
        assert!(cx.debug_bounds("credential-revealed").is_some());
        cx.update(|window, _| assert!(window.is_window_active()));
        cx.deactivate_window();
        cx.update(|window, _| assert!(!window.is_window_active()));
        cx.run_until_parked();
        assert!(view.read_with(cx, |app, _| app.management.revealed.is_none()));
    }

    #[gpui::test]
    fn short_editor_scrolls_to_the_disclosed_fields(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, cx| fixture(cx));
        cx.simulate_resize(size(px(580.), px(610.)));
        view.update(cx, |app, cx| {
            app.open_edit_profile("bucket");
            cx.notify()
        });
        cx.run_until_parked();
        let list = cx.debug_bounds("profile-fields").unwrap();
        let eye = cx.debug_bounds("credential-reveal-bucket").unwrap();
        assert!(list.contains(&eye.center()), "{list:?}, {eye:?}");
        click(cx, "credential-reveal-bucket");
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let details = cx.debug_bounds("credential-revealed").unwrap();
        let hide = cx.debug_bounds("credential-reveal-bucket").unwrap();
        assert!(
            hide.top() < eye.top() && list.contains(&hide.center()),
            "{eye:?}, {hide:?}"
        );
        assert!(details.bottom() <= list.bottom(), "{details:?}, {list:?}");
        assert!(details.right() <= list.right());
        click(cx, "credential-reveal-bucket");
        assert!(cx.debug_bounds("credential-revealed").is_none());
    }

    #[test]
    fn storage_passwords_never_fall_back_to_another_target() {
        let vault = CredentialVault::in_memory();
        for uri in ["smb://example.invalid/share", "sftp://user@example.invalid"] {
            let mut p = parse_quick_uri(uri).unwrap();
            let slot = LoginKey::for_profile(&p).unwrap();
            vault.set_password(&slot, "example-value").unwrap();
            let fields = read_fields(&vault, &slot, Some(&p), p.kind()).unwrap();
            assert_eq!(fields.len(), 1);
            assert_eq!(fields[0].0, "登录密码");
            assert!(fields[0].1.as_str() == "example-value");
            p.id = "different".into();
            assert!(read_fields(&vault, &slot, Some(&p), p.kind()).is_err());
            let other_slot = LoginKey::for_profile(&p).unwrap();
            assert!(read_fields(&vault, &other_slot, Some(&p), p.kind()).is_err());
            vault.forget(&slot).unwrap();
            assert!(read_fields(&vault, &slot, None, p.kind()).is_err());
        }
    }
}

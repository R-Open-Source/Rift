//! Per-connection secrets belong to the exact saved endpoint in the editor.
//! A connection list or a reusable-credentials search never scans the vault.
use super::*;

pub(super) struct PersonalLogin {
    key: LoginKey,
    saved: Option<Result<bool, String>>,
    _check: gpui::Task<()>,
}

impl RtermxApp {
    fn editing_login(&self) -> Option<(&ConnectionProfile, LoginKey)> {
        if !self.show_new_profile_modal
            || self.host_form.identity.is_some()
            || self.host_form.creating_key
            || self.host_form.selected.is_some()
            || !self.host_form.secret.is_empty()
            || !self.host_form.access_id.is_empty()
            || !self.host_form.token.is_empty()
        {
            return None;
        }
        let original = self.store.get(self.editing_profile_id.as_deref()?)?;
        let key = LoginKey::for_profile(original)?;
        // Never display an old server's secret below a different address,
        // username, authentication method or jump host.
        let proposed = self.pending_profile().ok()?;
        (LoginKey::for_profile(&proposed).as_ref() == Some(&key)).then_some((original, key))
    }

    pub(super) fn sync_personal_login(&mut self, cx: &mut Context<Self>) {
        let Some((profile, key)) = self.editing_login() else {
            self.management.personal = None;
            self.management.forgetting = None;
            return;
        };
        if self
            .management
            .personal
            .as_ref()
            .is_some_and(|p| p.key == key)
        {
            return;
        }
        let profile = profile.clone();
        let vault = self.vault.clone();
        let lookup = key.clone();
        self.management.forgetting = None;
        let task = cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move { vault.contains_profile(&profile) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(personal) = &mut app.management.personal
                    && personal.key == lookup
                {
                    personal.saved = Some(saved);
                    cx.notify();
                }
            });
        });
        self.management.personal = Some(PersonalLogin {
            key,
            saved: None,
            _check: task,
        });
    }

    pub(in crate::app) fn has_saved_login(&self) -> bool {
        self.management
            .personal
            .as_ref()
            .is_some_and(|saved| matches!(saved.saved, Some(Ok(true))))
    }

    pub(super) fn personal_is_saved(&self, key: &LoginKey) -> bool {
        self.management
            .personal
            .as_ref()
            .is_some_and(|saved| saved.key == *key && matches!(saved.saved, Some(Ok(true))))
    }

    pub(in crate::app) fn dismiss_personal_action(&mut self) -> bool {
        self.hide_credential() || self.management.forgetting.take().is_some()
    }

    fn clear_personal_login(&mut self, cx: &mut Context<Self>) {
        let Some((profile, key)) = self.editing_login() else {
            return;
        };
        if self.management.forgetting.as_ref() != Some(&key) || !self.personal_is_saved(&key) {
            return;
        }
        let profile = profile.clone();
        let vault = self.vault.clone();
        self.management.forgetting = None;
        self.host_form.saving = true;
        self.draft.error = None;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { vault.forget_profile(&profile) })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.host_form.saving = false;
                app.management.personal = None;
                if let Err(e) = result {
                    app.draft.error = Some(format!("清除凭据失败，{e}"));
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(in crate::app) fn login_controls(
        &self,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(5.))
            .h(px(31.))
            .flex_shrink_0();
        let kind = self.draft.protocol;
        let panel = div().flex().flex_col().flex_shrink_0();
        let selected = self.host_form.selected.as_ref();
        let saved = self
            .management
            .personal
            .as_ref()
            .and_then(|s| s.saved.as_ref());
        let Some((profile, key)) = self
            .editing_login()
            .filter(|(_, key)| self.personal_is_saved(key))
        else {
            let label = if selected.is_some() {
                "已选通用凭据"
            } else if let Some(Err(_)) = saved {
                "无法读取凭据"
            } else {
                "登录信息"
            };
            row = row
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(p.text_secondary)
                        .child(label),
                )
                .child(div().flex_1());
            if let Some(Err(error)) = saved {
                row = row.child(
                    icon_button(
                        "credential-retry",
                        Icon::Restart,
                        error.clone(),
                        p,
                        cx.listener(|app, _, _, cx| {
                            app.management.personal = None;
                            cx.notify();
                        }),
                    )
                    .size(px(24.)),
                );
            }
            if kind != ProtocolKind::Sftp {
                row = row.child(self.identity_button(p, cx));
            }
            if selected.is_some() {
                row = row.child(
                    icon_button(
                        "credential-unselect",
                        Icon::Close,
                        "取消使用通用凭据",
                        p,
                        cx.listener(|app, _, _, cx| {
                            app.host_form.reset_choice();
                            cx.notify();
                        }),
                    )
                    .size(px(24.)),
                );
            }
            return panel.child(row);
        };
        let id = profile.id.clone();
        if self.management.forgetting.as_ref() == Some(&key) {
            return panel.child(
                row.child(
                    div()
                        .flex_1()
                        .text_size(px(12.))
                        .child("清除此连接已保存的凭据？"),
                )
                .child(
                    icon_button(
                        format!("credential-cancel-{id}"),
                        Icon::Close,
                        "取消",
                        p,
                        cx.listener(|app, _, _, cx| {
                            app.management.forgetting = None;
                            cx.notify();
                        }),
                    )
                    .size(px(24.)),
                )
                .child(action_button(
                    format!("credential-confirm-{id}"),
                    "清除",
                    true,
                    ThemePalette {
                        accent: p.danger,
                        ..p
                    },
                    cx.listener(|app, _, _, cx| app.clear_personal_login(cx)),
                )),
            );
        }
        let forget = key.clone();
        row = row
            .child(
                div()
                    .debug_selector(|| "profile-login-stored".into())
                    .text_color(p.text_secondary)
                    .text_size(px(12.))
                    .child("已加密保存"),
            )
            .child(self.credential_eye(
                format!("credential-reveal-{id}"),
                &key,
                Some(profile),
                kind,
                p,
                cx,
            ))
            .child(
                icon_button(
                    format!("credential-forget-{id}"),
                    Icon::Trash,
                    "清除此连接的凭据",
                    p,
                    cx.listener(move |app, _, _, cx| {
                        app.hide_credential();
                        app.management.forgetting = Some(forget.clone());
                        cx.notify();
                    }),
                )
                .size(px(25.)),
            )
            .child(div().flex_1());
        if kind != ProtocolKind::Sftp {
            row = row.child(self.identity_button(p, cx));
        }
        self.with_credential_details(panel.child(row), &key, p, &self.host_form.scroll)
    }
}

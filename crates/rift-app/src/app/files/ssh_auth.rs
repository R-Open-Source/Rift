//! Per-challenge authentication choices. A selected path is local to this
//! SSH hop, never parsed from a server-supplied instruction or password.
use super::*;
use rift_desktop::{SshLoginMethods, SshSecretKind};
use zeroize::Zeroize;

pub(super) struct PendingKey {
    pub(super) tab: u64,
    pub(super) profile: ConnectionProfile,
    pub(super) path: PathBuf,
    pub(super) secret: zeroize::Zeroizing<String>,
    pub(super) accepted: tokio::sync::oneshot::Receiver<()>,
}

#[derive(Default)]
pub(super) struct KeyPicker {
    pub(super) selected: Option<PathBuf>,
    pub(super) remember: bool,
    encrypted: Option<Result<bool, String>>,
    // Changing key, method, closing a tab or cancelling the challenge drops
    // the task, including a pending native file picker.
    task: Option<gpui::Task<()>>,
}

impl AuthPrompt {
    pub(super) fn methods(&self) -> Option<SshLoginMethods> {
        self.ssh.as_ref()?.methods
    }

    pub(super) fn needs_secret(&self) -> bool {
        !self.confirm_key
            && self
                .key_picker
                .as_ref()
                .is_none_or(|picker| matches!(picker.encrypted, Some(Ok(true))))
    }

    pub(super) fn key_error(&self) -> Option<String> {
        let picker = self.key_picker.as_ref()?;
        match &picker.encrypted {
            None if picker.selected.is_none() => Some("请选择 SSH 密钥".into()),
            None => Some("正在读取密钥，请稍候".into()),
            Some(Err(error)) => Some(error.clone()),
            Some(Ok(true)) if self.auth.password.is_empty() => Some("请输入私钥口令".into()),
            _ => None,
        }
    }
}

impl RiftApp {
    // Consume confirmations on the existing SSH wake path. The network
    // runtime never schedules GPUI tasks or mutates the profile store.
    pub(super) fn collect_accepted_keys(&mut self, cx: &mut Context<Self>) {
        use tokio::sync::oneshot::error::TryRecvError;
        for mut pending in std::mem::take(&mut self.file_ui.pending_keys) {
            match pending.accepted.try_recv() {
                Ok(()) => {
                    self.remember_login_key(pending.profile, pending.path, pending.secret, cx)
                }
                Err(TryRecvError::Empty) => self.file_ui.pending_keys.push(pending),
                Err(TryRecvError::Closed) => (),
            }
        }
    }

    fn switch_ssh_method(&mut self, id: u64, key: bool, cx: &mut Context<Self>) {
        let Some(prompt) = self.file_ui.auth.get_mut(&id) else {
            return;
        };
        let Some(methods) = prompt.methods() else {
            return;
        };
        if prompt.key_picker.is_some() == key
            || (key && !methods.public_key)
            || (!key && !methods.password)
        {
            return;
        }
        prompt.auth.password.zeroize();
        prompt.key_picker = key.then(KeyPicker::default);
        self.text_editor.clear_secret();
        self.file_ui.error = None;
        if key {
            self.refresh_local_keys(cx);
        }
        self.restore_auth_focus();
        cx.notify();
    }

    fn select_login_key(&mut self, id: u64, path: PathBuf, cx: &mut Context<Self>) {
        let Some(prompt) = self.file_ui.auth.get_mut(&id) else {
            return;
        };
        let Some(picker) = prompt.key_picker.as_mut() else {
            return;
        };
        if picker.selected.as_ref() == Some(&path) && matches!(picker.encrypted, Some(Ok(_))) {
            return;
        }
        prompt.auth.password.zeroize();
        picker.remember = false;
        picker.selected = Some(path.clone());
        picker.encrypted = None;
        picker.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { rift_desktop::key_requires_passphrase(&path) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(current) = app
                    .file_ui
                    .auth
                    .get_mut(&id)
                    .and_then(|a| a.key_picker.as_mut())
                {
                    current.encrypted = Some(result);
                    if app.active_tab().is_some_and(|t| t.id == id) {
                        app.file_ui.error = None;
                        app.restore_auth_focus();
                    }
                    cx.notify();
                }
            });
        }));
        self.file_ui.error = None;
        self.text_editor.clear_secret();
        self.restore_auth_focus();
        cx.notify();
    }

    fn browse_login_key(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(picker) = self
            .file_ui
            .auth
            .get_mut(&id)
            .and_then(|a| a.key_picker.as_mut())
        else {
            return;
        };
        if picker.selected.is_some() && picker.encrypted.is_none() {
            return;
        }
        let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择 SSH 私钥".into()),
        });
        picker.task = Some(cx.spawn(async move |this, cx| {
            let result = prompt.await;
            let _ = this.update(cx, |app, cx| {
                if !app.active_tab().is_some_and(|t| t.id == id) {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            app.select_login_key(id, path, cx);
                        }
                    }
                    Ok(Ok(None)) => (),
                    _ => {
                        app.file_ui.error = Some("无法打开文件选择器".into());
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub(super) fn ssh_login_options(
        &self,
        id: u64,
        prompt: &AuthPrompt,
        methods: SshLoginMethods,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut body = div().flex().flex_col().gap(px(9.)).flex_shrink_0();
        let key = prompt.key_picker.is_some();
        if methods.public_key && methods.password {
            let mut tabs = div().flex().rounded(px(8.)).p(px(3.)).bg(p.bg_window);
            for (is_key, name, label, glyph) in [
                (false, "ssh-use-password", "密码", Icon::Identity),
                (true, "ssh-use-key", "SSH 密钥", Icon::Key),
            ] {
                let active = is_key == key;
                tabs = tabs.child(
                    div()
                        .id(name)
                        .debug_selector(move || name.into())
                        .flex_1()
                        .flex()
                        .h(px(30.))
                        .items_center()
                        .justify_center()
                        .gap(px(6.))
                        .text_size(px(12.))
                        .rounded(px(6.))
                        .subtle_button()
                        .text_color(if active { p.accent } else { p.text_secondary })
                        .when(active, |s| s.bg(p.accent_soft))
                        .when(!active, |s| s.hover(move |s| s.bg(p.bg_elevated)))
                        .child(glyph.draw(14., if active { p.accent } else { p.text_muted }))
                        .child(label)
                        .on_click(
                            cx.listener(move |app, _, _, cx| app.switch_ssh_method(id, is_key, cx)),
                        ),
                );
            }
            body = body.child(tabs);
        }
        if let Some(retry) = methods.retry {
            body = body.child(
                div()
                    .text_size(px(12.))
                    .text_color(p.danger)
                    .child(match retry {
                        SshSecretKind::Password => "登录密码未通过验证，请重试",
                        SshSecretKind::KeyPassphrase => "密钥未通过验证，请检查密钥或口令",
                    }),
            );
        }
        let Some(picker) = &prompt.key_picker else {
            return body;
        };
        let mut keys = self.known_keys();
        if let ConnectionConfig::Ssh(config) = &prompt.profile.config
            && let rift_core::SshAuth::PrivateKey { key_path, .. } = &config.auth
        {
            keys.entry(self.local_key_path(key_path))
                .or_insert_with(|| "当前连接".into());
        }
        if let Some(selected) = &picker.selected {
            keys.entry(selected.clone())
                .or_insert_with(|| "本机文件".into());
        }
        let mut list = div()
            .id("ssh-login-keys")
            .debug_selector(|| "ssh-login-keys".into())
            .flex()
            .flex_col()
            .flex_shrink_0()
            .gap(px(2.))
            .max_h(px(172.))
            .overflow_y_scroll()
            .p(px(3.))
            .bg(p.bg_window)
            .rounded(px(7.))
            .on_scroll(|_, _, cx| cx.stop_propagation());
        for (i, (path, kind)) in keys.into_iter().enumerate() {
            let current = picker.selected.as_ref() == Some(&path);
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            list =
                list.child(
                    div()
                        .id(("ssh-login-key", i))
                        .debug_selector(move || format!("ssh-login-key-{i}"))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .px(px(9.))
                        .h(px(36.))
                        .gap(px(8.))
                        .rounded(px(5.))
                        .subtle_button()
                        .when(current, |s| s.bg(p.accent_soft))
                        .when(!current, |s| s.hover(move |s| s.bg(p.bg_elevated)))
                        .child(Icon::Key.draw(15., p.accent))
                        .child(div().flex_1().min_w(px(0.)).truncate().child(name))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(p.text_muted)
                                .child(kind),
                        )
                        .when(current, |s| s.child(Icon::Check.draw(14., p.accent)))
                        .on_click(cx.listener(move |app, _, _, cx| {
                            app.select_login_key(id, path.clone(), cx)
                        })),
                );
        }
        list = list.child(
            div()
                .id("ssh-login-browse")
                .debug_selector(|| "ssh-login-browse".into())
                .subtle_button()
                .flex()
                .flex_shrink_0()
                .h(px(34.))
                .items_center()
                .gap(px(8.))
                .px(px(9.))
                .rounded(px(5.))
                .hover(move |s| s.bg(p.bg_elevated))
                .text_color(p.text_secondary)
                .text_size(px(12.))
                .child(Icon::Folder.draw(15., p.text_secondary))
                .child("从文件选择…")
                .on_click(cx.listener(move |app, _, _, cx| app.browse_login_key(id, cx))),
        );
        body = body.child(list);
        if methods.interactive {
            body = body.child(action_button(
                "ssh-login-interactive",
                "使用交互验证",
                false,
                p,
                cx.listener(move |app, _, _, cx| {
                    if let Some(mut prompt) = app.file_ui.auth.remove(&id)
                        && let Some(ssh) = prompt.ssh
                    {
                        prompt.auth.password.zeroize();
                        app.dismiss_file_popup();
                        ssh.request_interactive();
                        cx.notify();
                    }
                }),
            ));
        }
        if let Some(Err(error)) = &picker.encrypted {
            body = body.child(
                div()
                    .text_color(p.danger)
                    .text_size(px(12.))
                    .child(error.clone()),
            );
        } else if picker.selected.is_some() && picker.encrypted.is_none() {
            body = body.child(
                div()
                    .text_color(p.text_muted)
                    .text_size(px(12.))
                    .child("正在读取密钥…"),
            );
        }
        body
    }
}

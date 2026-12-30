//! A key card expands in place. Only an explicit reveal reads the private
//! text into the UI and that task is cancelled when the detail closes.
use super::*;
use rift_desktop::{SshKeyDetails, SshKeyImport};
use zeroize::Zeroizing;

pub(super) struct KeyPreview {
    pub(super) path: PathBuf,
    pub(super) query: String,
    info: Option<Result<SshKeyDetails, String>>,
    private: Option<Zeroizing<String>>,
    revealing: bool,
    error: Option<String>,
    task: Option<gpui::Task<()>>,
    scroll: std::cell::Cell<bool>,
}

impl RiftApp {
    pub(super) fn toggle_key_preview(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let closing = self
            .management
            .key_preview
            .as_ref()
            .is_some_and(|p| p.path == path);
        self.hide_credential();
        self.management.remove_identity = None;
        cx.notify();
        if closing || !self.showing_credentials() || !self.known_keys().contains_key(&path) {
            return;
        }
        let source = path.clone();
        let task = cx.spawn(async move |this, cx| {
            let info = cx
                .background_executor()
                .spawn(async move { SshKeyImport::from_file(&source)?.details() })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(active) = &mut app.management.key_preview {
                    active.info = Some(info);
                    active.scroll.set(true);
                    cx.notify();
                }
            });
        });
        self.management.key_preview = Some(KeyPreview {
            path,
            query: self.management.credential_query.clone(),
            info: None,
            private: None,
            revealing: false,
            error: None,
            task: Some(task),
            scroll: std::cell::Cell::new(false),
        });
    }

    fn toggle_private_key(&mut self, cx: &mut Context<Self>) {
        let Some(active) = &mut self.management.key_preview else {
            return;
        };
        if !matches!(active.info, Some(Ok(_))) {
            return;
        }
        active.task = None;
        active.private = None;
        active.error = None;
        active.revealing = !active.revealing;
        cx.notify();
        if !active.revealing {
            return;
        }
        let path = active.path.clone();
        active.task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let file = SshKeyImport::from_file(&path)?;
                    Ok::<_, String>((file.details()?, file.private))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(active) = &mut app.management.key_preview {
                    match result {
                        Ok((info, private))
                            if active.info.as_ref().and_then(|r| r.as_ref().ok())
                                == Some(&info) =>
                        {
                            active.private = Some(private);
                            active.scroll.set(true);
                        }
                        _ => {
                            active.revealing = false;
                            active.error = Some("密钥已变化或无法读取，请重新打开".into());
                        }
                    }
                    cx.notify();
                }
            });
            cx.background_executor()
                .timer(Duration::from_secs(15))
                .await;
            let _ = this.update(cx, |app, cx| {
                if let Some(active) = &mut app.management.key_preview {
                    active.private = None;
                    active.revealing = false;
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn render_key_preview(
        &self,
        preview: &KeyPreview,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = &preview.path;
        let mut body = div()
            .debug_selector(|| "ssh-key-details".into())
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(9.))
            .p(px(14.))
            .rounded(px(10.))
            .border_1()
            .border_color(p.border)
            .bg(p.bg_surface)
            .text_size(px(12.));
        let mut header = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(Icon::Key.draw(16., p.accent))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    ),
            );
        if let Some(Ok(info)) = &preview.info {
            header = header.child(div().text_color(p.text_muted).child(format!(
                "{}  ·  {}",
                info.algorithm,
                if info.encrypted {
                    "已加密"
                } else {
                    "无口令"
                }
            )));
        }
        body = body.child(header.child(icon_button(
            "ssh-key-close",
            Icon::Close,
            "收起详情",
            p,
            cx.listener(|app, _, _, cx| {
                app.hide_credential();
                cx.notify();
            }),
        )));
        match &preview.info {
            None => body = body.child("正在读取密钥信息…"),
            Some(Err(e)) => body = body.child(div().text_color(p.danger).child(e.clone())),
            Some(Ok(info)) => {
                if let Some(fp) = &info.fingerprint {
                    let copied = fp.clone();
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(div().flex_1().min_w(px(0.)).child(value(
                                "ssh-key-fingerprint",
                                fp,
                                p,
                            )))
                            .child(icon_button(
                                "copy-key-fingerprint",
                                Icon::Copy,
                                "复制指纹",
                                p,
                                move |_, _, cx| {
                                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                        copied.clone(),
                                    ));
                                },
                            )),
                    );
                }
                if !info.public.is_empty() {
                    let source = path.clone();
                    body = body
                        .child(field("公钥", p).child(icon_button(
                            "detail-copy-public-key",
                            Icon::Copy,
                            "复制公钥",
                            p,
                            cx.listener(move |app, _, _, cx| {
                                app.copy_public_key(source.clone(), cx)
                            }),
                        )))
                        .child(value("ssh-key-public", &info.public, p));
                } else {
                    body = body.child(div().text_color(p.text_muted).child("未找到配对公钥"));
                }
                if !info.certificate.is_empty() {
                    body = body.child(field("用户证书", p)).child(value(
                        "ssh-key-certificate",
                        &info.certificate,
                        p,
                    ));
                }
                let open = preview.revealing;
                body = body.child(
                    field("私钥", p)
                        .child(if open {
                            "15 秒后隐藏"
                        } else {
                            "••••••••"
                        })
                        .child(icon_button(
                            "ssh-key-eye",
                            if open { Icon::EyeOff } else { Icon::Eye },
                            if open {
                                "隐藏私钥"
                            } else {
                                "查看私钥 · 15 秒后隐藏"
                            },
                            p,
                            cx.listener(|app, _, _, cx| app.toggle_private_key(cx)),
                        )),
                );
                if let Some(text) = &preview.private {
                    body = body.child(value("ssh-key-private", text, p));
                }
                if let Some(error) = &preview.error {
                    body = body.child(div().text_color(p.danger).child(error.clone()));
                }
            }
        }
        let matches = |other: &std::path::Path| self.local_key_path(other) == *path;
        let identities = self
            .settings
            .settings()
            .login_identities
            .iter()
            .filter(|id| id.key_path.as_deref().is_some_and(matches))
            .map(|id| id.name.as_str())
            .collect::<Vec<_>>();
        let hosts = self
            .store
            .profiles()
            .iter()
            .filter_map(|profile| {
                let auth = match &profile.config {
                    ConnectionConfig::Ssh(c) => &c.auth,
                    ConnectionConfig::Sftp(c) => &c.auth,
                    _ => return None,
                };
                matches!(auth,rift_core::SshAuth::PrivateKey{key_path,..} if matches(key_path))
                    .then(|| profile.display_name())
            })
            .collect::<Vec<_>>();
        for (label, items) in [("关联凭据", identities), ("关联连接", hosts)] {
            if !items.is_empty() {
                body = body.child(
                    div()
                        .whitespace_normal()
                        .child(format!("{label}    {}", items.join("、"))),
                );
            }
        }
        body = body.child(
            div()
                .text_color(p.text_muted)
                .whitespace_normal()
                .child(path.to_string_lossy().into_owned()),
        );
        let scroll = self.management.credential_scroll.clone();
        let panel = div()
            .w_full()
            .flex_shrink_0()
            .child(body)
            .on_children_prepainted({
                let reveal = preview.info.is_some() && preview.scroll.replace(false);
                move |children, window, _| {
                    if reveal && let Some(bounds) = children.first() {
                        let viewport = scroll.bounds();
                        let dy = (bounds.bottom() + px(10.) - viewport.bottom())
                            .max(px(0.))
                            .min((bounds.top() - viewport.top()).max(px(0.)));
                        if dy > px(0.) {
                            let mut offset = scroll.offset();
                            offset.y = (offset.y - dy).max(-scroll.max_offset().y);
                            scroll.set_offset(offset);
                            window.request_animation_frame();
                        }
                    }
                }
            });
        self.present(panel, "ssh-key-detail-in", 5., cx)
    }
}

fn field(label: &'static str, p: ThemePalette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(7.))
        .text_color(p.text_muted)
        .child(label)
        .child(div().flex_1())
}

fn value(id: &'static str, text: &str, p: ThemePalette) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .w_full()
        .max_h(px(170.))
        .bg(p.bg_window)
        .rounded(px(6.))
        .px(px(9.))
        .py(px(7.))
        .font_family("JetBrains Mono")
        .text_size(px(12.))
        .line_height(px(18.))
        .overflow_scroll()
        .child(SharedString::from(text.trim_end()))
}

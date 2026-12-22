//! A key entry is a local reference, never an exported copy of a private key.
//! Automatic discovery considers only paired public files, and reads their
//! algorithm name. OpenSSH opens the private key when the host connects.
use super::*;
use rtermx_desktop::public_companion;
use std::{collections::BTreeMap, fs, io::Read, path::Path};

fn algorithm(public: &Path) -> Option<String> {
    if !public.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut buf = [0u8; 96];
    let count = fs::File::open(public).ok()?.read(&mut buf).ok()?;
    // Do not reject valid keys whose UTF-8 comment straddles the read limit.
    let token = buf[..count].split(u8::is_ascii_whitespace).next()?;
    match std::str::from_utf8(token).ok()? {
        "ssh-ed25519" => Some("Ed25519".into()),
        "ssh-rsa" => Some("RSA".into()),
        "ssh-dss" => Some("DSA".into()),
        algorithm if algorithm.starts_with("ecdsa-sha2-") => Some("ECDSA".into()),
        algorithm if algorithm.starts_with("sk-") => Some("FIDO2".into()),
        _ => None,
    }
}

fn discover(directory: &Path) -> BTreeMap<PathBuf, String> {
    let mut keys = BTreeMap::new();
    if let Ok(entries) = directory.read_dir() {
        for item in entries.flatten() {
            let public = item.path();
            if public.extension().is_none_or(|s| s != "pub") {
                continue;
            }
            let key = public.with_extension("");
            if key.is_file()
                && let Some(kind) = algorithm(&public)
            {
                keys.insert(key, kind);
            }
        }
    }
    keys
}

fn import(path: &Path) -> Result<(PathBuf, String), String> {
    let key = if path.extension().is_some_and(|s| s == "pub") {
        path.with_extension("")
    } else {
        path.to_owned()
    };
    if !key.is_file() {
        return Err("找不到私钥，请选择私钥文件或配对的公钥".into());
    }
    let mut header = Zeroizing::new([0u8; 48]);
    let n = fs::File::open(&key)
        .and_then(|mut f| f.read(&mut *header))
        .map_err(|_| "无法读取选中的密钥文件")?;
    let first = header[..n]
        .split(|b| *b == b'\n' || *b == b'\r')
        .next()
        .unwrap_or_default();
    if !first.starts_with(b"-----BEGIN ") || !first.ends_with(b"PRIVATE KEY-----") {
        return Err("请选择 OpenSSH 或 PEM 格式的私钥".into());
    }
    let kind = algorithm(&public_companion(&key)).unwrap_or_else(|| "SSH 私钥".into());
    Ok((key, kind))
}

impl RtermxApp {
    // Use the same key for automatic discovery and a host stored as ~/.ssh/id.
    // Do not resolve symlinks or read the private file to compare names.
    pub(in crate::app) fn local_key_path(&self, path: &Path) -> PathBuf {
        if let Some(home) = self
            .management
            .public_key_dir
            .as_deref()
            .and_then(Path::parent)
            && let Ok(rest) = path.strip_prefix("~/")
        {
            return home.join(rest);
        }
        path.to_owned()
    }

    pub(in crate::app) fn refresh_local_keys(&mut self, cx: &mut Context<Self>) {
        let dirs = [self.management.public_key_dir.clone(), self.app_key_dir()];
        let paths: Vec<_> = self
            .settings
            .settings()
            .ssh_keys
            .iter()
            .map(|p| self.local_key_path(p))
            .collect();
        cx.spawn(async move |this, cx| {
            let keys = cx
                .background_executor()
                .spawn(async move {
                    let mut keys = dirs
                        .into_iter()
                        .flatten()
                        .flat_map(|dir| discover(&dir))
                        .collect::<BTreeMap<_, _>>();
                    for path in paths {
                        let label = if !path.is_file() {
                            "文件不存在".into()
                        } else {
                            algorithm(&public_companion(&path)).unwrap_or_else(|| "SSH 私钥".into())
                        };
                        keys.insert(path, label);
                    }
                    keys
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.management.local_keys = keys;
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::app) fn known_keys(&self) -> BTreeMap<PathBuf, String> {
        let mut keys = self.management.local_keys.clone();
        let prefs = self.settings.settings();
        for path in prefs.ssh_keys.iter().chain(
            prefs
                .ssh_identities
                .iter()
                .filter_map(|id| id.key_path.as_ref()),
        ) {
            keys.entry(self.local_key_path(path))
                .or_insert_with(|| "SSH 私钥".into());
        }
        for profile in self.store.profiles() {
            let auth = match &profile.config {
                ConnectionConfig::Ssh(c) => &c.auth,
                ConnectionConfig::Sftp(c) => &c.auth,
                _ => continue,
            };
            if let rtermx_core::SshAuth::PrivateKey { key_path, .. } = auth {
                keys.entry(self.local_key_path(key_path))
                    .or_insert_with(|| "SSH 私钥".into());
            }
        }
        keys
    }

    pub(in crate::app) fn choose_keys(&mut self, for_host: bool, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: !for_host,
            prompt: Some("选择 SSH 私钥".into()),
        });
        cx.spawn(async move |this, cx| {
            let paths = match prompt.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Ok(None)) => return,
                _ => {
                    let _ = this.update(cx, |app, cx| {
                        if for_host {
                            app.draft.error = Some("无法打开文件选择器".into());
                        } else {
                            app.management.credential_error = Some("无法打开文件选择器".into());
                        }
                        cx.notify();
                    });
                    return;
                }
            };
            let results = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .iter()
                        .map(|path| import(path))
                        .collect::<Result<Vec<_>, _>>()
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if for_host {
                    if !app.show_new_profile_modal
                        || !matches!(app.draft.protocol, ProtocolKind::Ssh | ProtocolKind::Sftp)
                    {
                        return;
                    }
                    match results {
                        Ok(entries) => {
                            if let Some((path, _)) = entries.first() {
                                app.draft.key_path = path.to_string_lossy().into_owned();
                                app.draft.error = None;
                                app.close_host_picker();
                            }
                        }
                        Err(e) => app.draft.error = Some(e),
                    }
                } else {
                    app.management.credential_error = match results {
                        Ok(entries) => {
                            let mut next = app.settings.clone();
                            next.settings_mut()
                                .ssh_keys
                                .extend(entries.iter().map(|(path, _)| path.clone()));
                            match next.save() {
                                Ok(()) => {
                                    app.settings = next;
                                    app.management.local_keys.extend(entries);
                                    None
                                }
                                Err(e) => Some(e.to_string()),
                            }
                        }
                        Err(e) => Some(e),
                    };
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn app_key_dir(&self) -> Option<PathBuf> {
        self.settings
            .path()?
            .parent()
            .map(|parent| parent.join("ssh-keys"))
    }

    pub(super) fn create_keypair(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.app_key_dir() else {
            self.draft.error = Some("无法访问本机密钥目录".into());
            return;
        };
        if self.host_form.confirm != self.host_form.secret {
            self.draft.error = Some("两次输入的口令不一致".into());
            return;
        }
        let name = self.draft.name.clone();
        let password = self.host_form.secret.clone();
        self.host_form.saving = true;
        self.draft.error = None;
        self.focused_target = FocusedTarget::None;
        self.text_editor.clear_secret();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { rtermx_desktop::generate_key(&dir, &name, &password) })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.host_form.saving = false;
                match result {
                    Ok(path) => {
                        app.management
                            .local_keys
                            .insert(path.clone(), "Ed25519".into());
                        app.management.key_filter = None;
                        app.management.credential_error = None;
                        app.close_new_profile_modal();
                        if app.show_new_profile_modal {
                            app.draft.key_path = path.to_string_lossy().into_owned();
                            app.draft.error = None;
                        }
                    }
                    Err(e) => app.draft.error = Some(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(in crate::app) fn copy_public_key(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.management.copied_key = None;
        cx.spawn(async move |this, cx| {
            let source = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { rtermx_desktop::read_public_key(&source) })
                .await;
            let _ = this.update(cx, |app, cx| {
                match result {
                    Ok(text) => {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        app.management.credential_error = None;
                        app.management.copied_key = Some(path.clone());
                    }
                    Err(e) => app.management.credential_error = Some(e),
                }
                cx.notify();
            });
            cx.background_executor()
                .timer(Duration::from_millis(1600))
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.management.copied_key.as_ref() == Some(&path) {
                    app.management.copied_key = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

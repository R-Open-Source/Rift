//! Keys are either explicit local references or app-managed local files.
//! Automatic discovery considers only paired public files, and reads their
//! algorithm name. The native client opens the private key when the host connects.
use super::*;
use rift_desktop::public_companion;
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
    let key = if let Some(name) = path
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix("-cert.pub"))
    {
        path.with_file_name(name)
    } else if path.extension().is_some_and(|s| s == "pub") {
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

impl RiftApp {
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
                .login_identities
                .iter()
                .filter_map(|id| id.key_path.as_ref()),
        ) {
            keys.entry(self.local_key_path(path))
                .or_insert_with(|| "SSH 私钥".into());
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
            let paths = prompt.await;
            let _ = this.update(cx, |app, cx| match paths {
                Ok(Ok(Some(paths))) => app.read_keys(paths, for_host, cx),
                Ok(Ok(None)) => (),
                _ => {
                    app.draft.error = Some("无法打开文件选择器".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn read_keys(
        &mut self,
        paths: Vec<PathBuf>,
        for_host: bool,
        cx: &mut Context<Self>,
    ) {
        if self.host_form.saving
            || !self.show_new_profile_modal
            || paths.is_empty()
            || self.host_form.key_text.is_some() == for_host
        {
            return;
        }
        if !for_host
            && paths.len() > 1
            && (self.host_form.nested()
                || !self.draft.name.is_empty()
                || self.host_form.key_text.as_ref().is_some_and(|key| {
                    !key.private.is_empty() || !key.public.is_empty() || !key.certificate.is_empty()
                }))
        {
            self.draft.error = Some("请只选择一份私钥，批量导入请使用空白表单".into());
            cx.notify();
            return;
        }
        self.host_form.saving = true;
        self.draft.error = None;
        self.close_host_picker();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let entries = paths
                        .iter()
                        .map(|p| import(p))
                        .collect::<Result<BTreeMap<_, _>, _>>()?;
                    let form = if !for_host && entries.len() == 1 {
                        let path = entries.keys().next().unwrap();
                        Some(rift_desktop::SshKeyImport::from_file(path)?)
                    } else {
                        None
                    };
                    Ok::<_, String>((entries, form))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.host_form.saving = false;
                match result {
                    Err(e) => app.draft.error = Some(e),
                    Ok((_, Some(form))) => {
                        app.draft.name = form
                            .source()
                            .and_then(Path::file_name)
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        app.host_form.key_text = Some(form);
                        app.host_form.secret = Default::default();
                        app.text_editor.clear_secret();
                        app.focused_target = FocusedTarget::ProfileName;
                        app.sync_text_editor();
                        app.host_form.scroll.set_offset(Default::default());
                    }
                    Ok((entries, None)) if for_host => {
                        if let Some(path) = entries.keys().next() {
                            app.draft.key_path = path.to_string_lossy().into_owned();
                        }
                    }
                    Ok((entries, None)) => {
                        if let Err(e) = app.register_key_paths(entries.keys().cloned()) {
                            app.draft.error = Some(e);
                        } else {
                            app.management.local_keys.extend(entries);
                            app.management.credential_error = None;
                            app.hide_credential();
                            app.close_new_profile_modal();
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn register_key_paths(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Result<(), String> {
        let mut next = self.settings.clone();
        next.settings_mut().ssh_keys.extend(paths);
        next.save().map_err(|e| e.to_string())?;
        self.settings = next;
        Ok(())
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
        let source = self.host_form.key_text.clone();
        let reference = source.as_ref().is_some_and(|key| key.source().is_some());
        if source.is_none() && self.host_form.confirm != self.host_form.secret {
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
                .spawn(async move {
                    let path = match source {
                        Some(content) => content.save(&dir, &name, &password),
                        None => rift_desktop::generate_key(&dir, &name, &password),
                    }?;
                    let kind =
                        algorithm(&public_companion(&path)).unwrap_or_else(|| "SSH 私钥".into());
                    Ok::<_, String>((path, kind))
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.host_form.saving = false;
                match result {
                    Ok((path, kind)) => {
                        if reference && let Err(e) = app.register_key_paths([path.clone()]) {
                            app.draft.error = Some(e);
                            cx.notify();
                            return;
                        }
                        app.management.local_keys.insert(path.clone(), kind);
                        app.hide_credential();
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

    // A key chosen in a login prompt is temporary unless explicitly
    // remembered. Persist the file reference only after SSH authentication.
    pub(in crate::app) fn remember_login_key(
        &mut self,
        original: ConnectionProfile,
        path: PathBuf,
        passphrase: Zeroizing<String>,
        cx: &mut Context<Self>,
    ) {
        if self.store.get(&original.id) != Some(&original) {
            self.status_message = "连接已更改，未保存本次密钥".into();
            cx.notify();
            return;
        }
        let mut updated = original.clone();
        let ConnectionConfig::Ssh(config) = &mut updated.config else {
            return;
        };
        config.auth = rift_core::SshAuth::PrivateKey {
            key_path: path,
            has_passphrase: false,
        };
        let Some(slot) = LoginKey::ssh_passphrase(&updated) else {
            return;
        };
        let old_password = LoginKey::ssh_password(&original);
        let new_password = LoginKey::ssh_password(&updated);
        let vault = self.vault.clone();
        cx.spawn(async move |this, cx| {
            let storage = vault.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut changes = Vec::new();
                    // Changing the key also changes the account's vault slot. Keep
                    // a password for the same host/user if used as a second factor.
                    if old_password != new_password
                        && let (Some(from), Some(to)) = (old_password, new_password)
                        && let Some(value) = storage.stored_login(&from)?
                    {
                        changes.push((to, value));
                    }
                    if !passphrase.is_empty() {
                        changes.push((slot, StoredLogin::new("", &passphrase, "")?));
                    }
                    LoginRollback::apply(&storage, changes)
                })
                .await;
            let rollback = match result {
                Ok(rollback) => rollback,
                Err(error) => {
                    let _ = this.update(cx, |app, cx| {
                        app.status_message = format!("已连接，密钥未保存，{error}");
                        cx.notify();
                    });
                    return;
                }
            };
            let saved = this
                .update(cx, |app, cx| {
                    let mut next = app.store.clone();
                    if app.store.get(&original.id) != Some(&original)
                        || next
                            .upsert(updated.clone())
                            .and_then(|_| next.save())
                            .is_err()
                    {
                        app.status_message = "已连接，连接已更改或无法写入，未保存密钥".into();
                        cx.notify();
                        return false;
                    }
                    app.store = next;
                    for tab in &mut app.tabs {
                        if tab.source_profile.as_ref() == Some(&original) {
                            tab.source_profile = Some(updated.clone());
                        }
                    }
                    if LoginKey::for_profile(&original) != LoginKey::for_profile(&updated) {
                        app.management.cleanup.push(original);
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !saved {
                let _ = cx
                    .background_executor()
                    .spawn(async move { rollback.restore(&vault) })
                    .await;
            }
        })
        .detach();
    }

    pub(in crate::app) fn copy_public_key(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.management.copied_key = None;
        cx.spawn(async move |this, cx| {
            let source = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { rift_desktop::read_public_key(&source) })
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

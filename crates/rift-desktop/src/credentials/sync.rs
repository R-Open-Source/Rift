//! Conversion between OS credentials and the in-memory, portable library.
//! No vault slot name or path is ever accepted from a remote device.
use super::*;
use crate::{SshKeyImport, certificate_companion, public_companion};
use rift_core::{LoginIdentity, ProfileStore, SettingsStore};
use rift_library::{Credentials, KeyBinding, KeyMaterial, Secret, SharedLogin, crypto};
use std::path::{Path, PathBuf};

const CHANGED: &str = "本机凭据已变更，请重新同步";

fn primary(profile: &ConnectionProfile) -> Option<LoginKey> {
    match &profile.config {
        ConnectionConfig::Ssh(_) => LoginKey::ssh_password(profile),
        ConnectionConfig::Sftp(c) if matches!(c.auth, SshAuth::PrivateKey { .. }) => None,
        _ => LoginKey::for_profile(profile),
    }
}

fn key_slot(profile: &ConnectionProfile) -> Option<LoginKey> {
    match &profile.config {
        ConnectionConfig::Ssh(_) => LoginKey::ssh_passphrase(profile),
        ConnectionConfig::Sftp(c) if matches!(c.auth, SshAuth::PrivateKey { .. }) => {
            LoginKey::for_profile(profile)
        }
        _ => None,
    }
}
fn key_path(profile: &ConnectionProfile) -> Option<&Path> {
    let auth = match &profile.config {
        ConnectionConfig::Ssh(c) => &c.auth,
        ConnectionConfig::Sftp(c) => &c.auth,
        _ => return None,
    };
    match auth {
        SshAuth::PrivateKey { key_path, .. } => Some(key_path),
        _ => None,
    }
}

fn as_login(secret: &Secret) -> Result<StoredLogin, String> {
    StoredLogin::new(&secret.username, &secret.password, &secret.token)
}
fn expanded(path: &Path) -> Result<PathBuf, String> {
    let path = match path.strip_prefix("~/") {
        Ok(tail) => std::env::home_dir()
            .ok_or("无法定位本机密钥目录")?
            .join(tail),
        Err(_) => path.to_owned(),
    };
    if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("绑定的 SSH 私钥不可读或是链接。请重新选择文件，或关闭私钥同步".into());
    }
    Ok(path)
}

/// Automatic jobs receive a non-interactive scope. Locked or
/// malformed keychain items are errors, never empty passwords or deletions.
pub struct CapturedCredentials {
    pub data: Credentials,
    include_keys: bool,
    identities: Vec<LoginIdentity>,
    vault: CredentialVault,
    slots: HashMap<LoginKey, Option<StoredLogin>>,
    paths: HashMap<String, PathBuf>,
}

impl CapturedCredentials {
    fn read(&mut self, key: LoginKey) -> Result<Option<Secret>, String> {
        let value = self.vault.stored_login(&key)?;
        let secret = value.as_ref().map(|v| Secret {
            username: v.0.username.clone(),
            password: v.0.password.clone(),
            token: v.0.token.clone(),
        });
        self.slots.insert(key, value);
        Ok(secret)
    }

    fn capture_key(&mut self, path: &Path, slot: Option<LoginKey>) -> Result<KeyBinding, String> {
        let full = expanded(path)?;
        let known = self
            .paths
            .iter()
            .find_map(|(id, p)| (p == &full).then(|| id.clone()));
        let id = if let Some(id) = known {
            id
        } else {
            let key = SshKeyImport::from_vault_file(&full, &self.vault)?;
            key.details()?;
            let id = self
                .data
                .register(KeyMaterial {
                    private: key.private.to_string(),
                    public: key.public,
                    certificate: key.certificate,
                })
                .map_err(|_| "无法保存 SSH 密钥")?;
            self.paths.insert(id.clone(), full);
            id
        };
        let passphrase = match slot {
            Some(k) => self
                .read(k)?
                .map(|s| s.password.clone())
                .unwrap_or_default(),
            None => String::new(),
        };
        Ok(KeyBinding { id, passphrase })
    }

    pub fn capture(
        vault: CredentialVault,
        profiles: &ProfileStore,
        identities: Vec<LoginIdentity>,
        include_keys: bool,
    ) -> Result<Self, String> {
        let mut source = Self {
            data: Credentials::default(),
            include_keys,
            identities: Vec::new(),
            vault,
            slots: HashMap::new(),
            paths: HashMap::new(),
        };
        for p in profiles.profiles() {
            if let Some(k) = primary(p)
                && let Some(mut s) = source.read(k)?
            {
                if let ConnectionConfig::S3(c) = &p.config
                    && s.username.is_empty()
                {
                    s.username = c.access_key_id.clone().unwrap_or_default();
                }
                source.data.logins.insert(p.id.clone(), s);
            }
            if include_keys && let Some(path) = key_path(p) {
                let key = source.capture_key(path, key_slot(p))?;
                source.data.profile_keys.insert(p.id.clone(), key);
            }
        }
        for record in &identities {
            record.validate().map_err(|_| "请先检查本机的通用凭据")?;
            let secret = if record.has_password {
                Some(
                    source
                        .read(LoginKey::for_identity(record))?
                        .ok_or("找不到已保存的通用凭据，请先检查系统凭据库")?,
                )
            } else {
                None
            };
            if include_keys && let Some(path) = &record.key_path {
                let key = source.capture_key(path, None)?;
                source.data.identity_keys.insert(record.id.clone(), key);
            }
            let identity = SharedLogin {
                name: record.name.clone(),
                protocol: record.protocol,
                username: record.username.clone(),
                secret,
            };
            if source
                .data
                .identities
                .insert(record.id.clone(), identity)
                .is_some()
            {
                return Err("通用凭据标识重复，请先核对本机记录".into());
            }
        }
        source.identities = identities;
        Ok(source)
    }

    /// Call only after the server has acknowledged the exact encrypted
    /// revision. Dropping the result without committing unwinds local writes.
    pub fn stage(
        self,
        library: &mut ProfileStore,
        incoming: &Credentials,
        directory: Option<&Path>,
    ) -> Result<CredentialImport, String> {
        let mut txn = CredentialImport {
            vault: self.vault.clone(),
            before: self.identities,
            after: Vec::new(),
            written: Vec::new(),
            created: Vec::new(),
            committed: false,
        };
        let mut paths = self.paths;
        let mut next = HashMap::new();
        if self.include_keys {
            for (id, key) in &incoming.keys {
                if let Some(p) = paths.get(id) {
                    let file = SshKeyImport::from_vault_file(p, &self.vault)?;
                    if file.private.as_str() != key.private
                        || file.public != key.public
                        || file.certificate != key.certificate
                    {
                        return Err(CHANGED.into());
                    }
                } else {
                    let root = directory.ok_or("找不到本机 SSH 密钥目录")?;
                    paths.insert(id.clone(), txn.store_key(root, key)?);
                }
            }
        }
        let resolve = |key: &KeyBinding| {
            paths
                .get(&key.id)
                .cloned()
                .ok_or_else(|| "找不到绑定的 SSH 私钥".to_string())
        };
        for mut p in library.profiles().to_vec() {
            let binding = incoming.profile_keys.get(&p.id);
            if self.include_keys {
                let auth = match &mut p.config {
                    ConnectionConfig::Ssh(c) => Some(&mut c.auth),
                    ConnectionConfig::Sftp(c) => Some(&mut c.auth),
                    _ => None,
                };
                if let Some(auth) = auth {
                    if let Some(b) = binding {
                        let path = resolve(b)?;
                        // Preserve the exact local path spelling (including ~)
                        // and authentication slot when reusing the same file.
                        let unchanged = self
                            .data
                            .profile_keys
                            .get(&p.id)
                            .is_some_and(|old| old.id == b.id);
                        if !unchanged || !matches!(auth, SshAuth::PrivateKey { .. }) {
                            let key = incoming.keys.get(&b.id).ok_or("SSH 私钥数据不完整")?;
                            let protected = rift_ssh::requires_passphrase(&key.private)
                                .map_err(|_| "无法识别同步的 SSH 私钥")?;
                            *auth = SshAuth::PrivateKey {
                                key_path: path,
                                has_passphrase: protected,
                            };
                        }
                    } else if matches!(auth, SshAuth::PrivateKey { .. }) {
                        *auth = SshAuth::Agent;
                    }
                    library
                        .upsert(p.clone())
                        .map_err(|_| "无法应用同步的 SSH 连接")?;
                }
                if let Some(k) = key_slot(&p) {
                    let login = binding
                        .filter(|b| !b.passphrase.is_empty())
                        .map(|b| StoredLogin::new("", &b.passphrase, ""))
                        .transpose()?;
                    next.insert(k, login);
                }
            }
            if let Some(k) = primary(&p) {
                let value = incoming.logins.get(&p.id).map(as_login).transpose()?;
                next.insert(k, value);
            }
        }

        let mut remaining = incoming.identities.clone();
        let order = txn
            .before
            .iter()
            .map(|i| i.id.clone())
            .chain(incoming.identities.keys().cloned());
        for id in order {
            let Some(s) = remaining.remove(&id) else {
                continue;
            };
            let mut record = s.identity(&id);
            let old = txn.before.iter().find(|r| {
                r.id == id && r.protocol == record.protocol && r.username == record.username
            });
            let binding = incoming.identity_keys.get(&id);
            if self.include_keys && (old.is_none() || self.data.identity_keys.get(&id) != binding) {
                record.key_path = binding.map(resolve).transpose()?;
            } else if let Some(old) = old {
                record.key_path.clone_from(&old.key_path);
            }
            record.validate().map_err(|_| "通用凭据内容不完整")?;
            next.insert(
                LoginKey::for_identity(&record),
                s.secret.as_ref().map(as_login).transpose()?,
            );
            txn.after.push(record);
        }
        // Remove only previously tracked slots. Hidden private-key slots and
        // credentials unrelated to this connection library are never visited.
        for key in self.slots.keys() {
            next.entry(key.clone()).or_insert(None);
        }
        for (key, value) in next {
            let before = self.slots.get(&key).cloned().flatten();
            if value == before && self.slots.contains_key(&key) {
                continue;
            }
            txn.write(key, before, value)?;
        }
        Ok(txn)
    }
}

struct Write {
    key: LoginKey,
    before: Option<StoredLogin>,
    after: Option<StoredLogin>,
}
pub struct CredentialImport {
    vault: CredentialVault,
    before: Vec<LoginIdentity>,
    after: Vec<LoginIdentity>,
    written: Vec<Write>,
    created: Vec<(PathBuf, same_file::Handle)>,
    committed: bool,
}

impl CredentialImport {
    fn write(
        &mut self,
        key: LoginKey,
        before: Option<StoredLogin>,
        after: Option<StoredLogin>,
    ) -> Result<(), String> {
        self.vault.exchange(&key, before.as_ref(), after.as_ref())?;
        if before != after {
            self.written.push(Write { key, before, after });
        }
        Ok(())
    }
    fn store_key(&mut self, directory: &Path, key: &KeyMaterial) -> Result<PathBuf, String> {
        let name = format!("sync_{}", uuid::Uuid::new_v4().simple());
        let path = directory.join(&name);
        let wrap = Zeroizing::new(crypto::random_key().map_err(|_| "无法生成本机保护密钥")?);
        let secret = Zeroizing::new(serde_json::to_string(&*wrap).map_err(|_| "无法保护同步密钥")?);
        self.write(
            LoginKey::local_key(&path),
            None,
            Some(StoredLogin::new("", &secret, "")?),
        )?;
        let created = SshKeyImport::save_protected(directory, &name, key, &wrap)?;
        for p in [
            created.clone(),
            public_companion(&created),
            certificate_companion(&created),
        ] {
            if p.is_file() {
                let handle =
                    same_file::Handle::from_path(&p).map_err(|_| "无法验证本机密钥文件")?;
                self.created.push((p, handle));
            }
        }
        Ok(created)
    }

    /// A probe or a reopened, already-current library must not rewrite
    /// connections.toml or the login identities. Check the captured identities
    /// even when nothing was staged, to catch edits made during the request.
    pub fn unchanged(&self, settings: &SettingsStore) -> bool {
        self.before == self.after
            && self.written.is_empty()
            && self.created.is_empty()
            && settings.settings().login_identities == self.before
    }

    pub fn commit(
        mut self,
        settings: &mut SettingsStore,
        library: &ProfileStore,
    ) -> Result<(), String> {
        if settings.settings().login_identities != self.before {
            return Err(CHANGED.into());
        }
        let updated = self.before != self.after;
        let mut next = settings.clone();
        if updated {
            next.settings_mut().login_identities = std::mem::take(&mut self.after);
            next.save().map_err(|_| "无法保存通用凭据")?;
        }
        if library.save().is_err() {
            if updated && settings.save().is_err() {
                return Err("本机连接和凭据回退失败，请检查磁盘".into());
            }
            return Err("无法保存本机连接库，请检查磁盘".into());
        }
        if updated {
            *settings = next;
        }
        self.committed = true;
        Ok(())
    }
}

impl Drop for CredentialImport {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        for item in self.written.drain(..).rev() {
            let _ = self
                .vault
                .exchange(&item.key, item.after.as_ref(), item.before.as_ref());
        }
        for (file, ours) in self.created.drain(..).rev() {
            if same_file::Handle::from_path(&file).is_ok_and(|h| h == ours) {
                let _ = std::fs::remove_file(file);
            }
        }
    }
}

impl CredentialVault {
    /// Serialize with other Rift writes. A concurrent edit must not be
    /// overwritten by either the import or its rollback.
    fn exchange(
        &self,
        key: &LoginKey,
        old: Option<&StoredLogin>,
        new: Option<&StoredLogin>,
    ) -> Result<(), String> {
        let mut guard = self.inner.lock().map_err(|_| "凭据存储不可用")?;
        let current = self.read_raw(&guard, key)?;
        let parsed = current
            .as_deref()
            .map(|s| serde_json::from_slice(s).map(StoredLogin))
            .transpose()
            .map_err(|_| "无法读取本机登录信息")?;
        if parsed.as_ref() != old {
            return Err(CHANGED.into());
        }
        if old == new {
            return Ok(());
        }
        if let Some(value) = new {
            let raw = Zeroizing::new(serde_json::to_vec(&value.0).map_err(|_| "无法编码登录信息")?);
            self.write_raw(&mut guard, key, Some(raw))
        } else {
            self.write_raw(&mut guard, key, None)
        }
    }
}

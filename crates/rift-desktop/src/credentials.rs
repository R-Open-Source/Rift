//! The operating system protects credentials or their local wrapping key. Neither
//! the keychain item name nor the profile file contains a password or access ID.
#[cfg(target_os = "macos")]
mod macos;
#[cfg(feature = "online")]
mod route;
use rift_core::{ConnectionConfig, ConnectionProfile, SessionAuth, SshAuth};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};
use zeroize::{Zeroize, Zeroizing};

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
// Keep the existing service identifier so saved logins survive the product rename.
const SERVICE: &str = "io.ayasukaran.rtermx.connections.v1";
pub const STORE_NAME: &str = if cfg!(target_os = "macos") {
    "macOS 钥匙串"
} else if cfg!(windows) {
    "Windows 凭据管理器"
} else {
    "系统密钥环"
};

/// The profile id distinguishes accounts in two otherwise identical bookmarks.
/// Repointing a saved connection must never disclose its credentials to a new server.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct LoginKey(String);
impl LoginKey {
    pub(crate) fn local_key(path: &std::path::Path) -> Self {
        Self(format!(
            "protected-key-{:x}",
            Sha256::digest(path.as_os_str().as_encoded_bytes())
        ))
    }

    #[cfg(feature = "online")]
    pub fn reign(slot: &str) -> Self {
        Self(format!("rift-reign-v1-{slot}"))
    }

    pub fn for_profile(p: &ConnectionProfile) -> Option<Self> {
        let identity = match &p.config {
            ConnectionConfig::LocalTerminal(_) => return None,
            ConnectionConfig::Ssh(c) => {
                // Preserve the old credential key for direct and manually entered jumps.
                let jump = c.jump_profile_id.as_ref().map_or_else(
                    || serde_json::json!(c.jump_host),
                    |id| serde_json::json!(["profile", id]),
                );
                serde_json::json!(["ssh", c.host, c.port, c.username, jump, c.auth])
            }
            ConnectionConfig::Sftp(c) => {
                serde_json::json!(["sftp", c.host, c.port, c.username, c.auth])
            }
            ConnectionConfig::Smb(c) => {
                serde_json::json!(["smb", c.host, c.port, c.domain, c.username, c.share])
            }
            ConnectionConfig::S3(c) => serde_json::json!([
                "s3",
                c.endpoint,
                c.use_tls,
                c.region,
                c.bucket,
                c.force_path_style
            ]),
        };
        let digest = Sha256::digest(serde_json::to_vec(&(&p.id, identity)).ok()?);
        Some(Self(format!("{digest:x}")))
    }

    pub fn ssh_password(p: &ConnectionProfile) -> Option<Self> {
        matches!(p.config, ConnectionConfig::Ssh(_))
            .then(|| Self::for_ssh_prompt(p, "password"))
            .flatten()
    }

    pub fn ssh_passphrase(p: &ConnectionProfile) -> Option<Self> {
        matches!(p.config, ConnectionConfig::Ssh(_))
            .then(|| Self::for_ssh_prompt(p, "key"))
            .flatten()
    }

    pub fn for_identity(identity: &rift_core::LoginIdentity) -> Self {
        // Preserve all existing SSH identity keys. Never interpret an object
        // storage key as a password after a metadata change.
        match identity.protocol {
            rift_core::ProtocolKind::Ssh => Self::identity(&identity.id),
            kind => Self(format!(
                "{}-{}",
                kind.scheme(),
                Self::identity(&identity.id).0
            )),
        }
    }

    pub fn identity(id: &str) -> Self {
        Self(format!("identity-{:x}", Sha256::digest(id.as_bytes())))
    }

    /// The password and key passphrase are distinct even when the login uses
    /// a default identity file selected by the SSH client.
    pub(crate) fn for_ssh_prompt(p: &ConnectionProfile, kind: &str) -> Option<Self> {
        let mut key = Self::for_profile(p)?;
        if kind == "key"
            && let ConnectionConfig::Ssh(cfg) = &p.config
            && !matches!(cfg.auth, SshAuth::PrivateKey { .. })
        {
            return None;
        }
        key.0.push_str(kind);
        Some(key)
    }
}

/// An opaque credential for explicit copies and transactional rollback.
/// Only the vault can decode or persist its contents.
#[derive(PartialEq, Eq, Clone)]
pub struct StoredLogin(Login);

impl StoredLogin {
    pub fn new(username: &str, password: &str, token: &str) -> Result<Self, String> {
        if password.is_empty()
            || [username, password, token]
                .iter()
                .any(|s| s.contains(['\0', '\n', '\r']))
        {
            return Err("凭据不能为空或包含换行".into());
        }
        Ok(Self(Login {
            username: username.to_owned(),
            password: password.to_owned(),
            token: token.to_owned(),
        }))
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone)]
struct Login {
    username: String,
    password: String,
    token: String,
}
impl Drop for Login {
    fn drop(&mut self) {
        self.username.zeroize();
        self.password.zeroize();
        self.token.zeroize();
    }
}

#[cfg(feature = "online")]
mod sync;
#[cfg(feature = "online")]
pub use sync::{CapturedCredentials, CredentialImport};

enum Backend {
    System,
    /// For the app's explicit in-memory/test constructor only. Never a fallback
    /// for a locked or unavailable OS credential store.
    Memory(HashMap<String, Zeroizing<Vec<u8>>>),
}
#[derive(Clone)]
pub struct CredentialVault {
    inner: Arc<Mutex<Backend>>,
    changes: Arc<AtomicU64>,
    #[cfg(target_os = "macos")]
    access: macos::Access,
}

impl CredentialVault {
    fn new(backend: Backend) -> Self {
        Self {
            inner: Arc::new(Mutex::new(backend)),
            changes: Arc::new(AtomicU64::new(0)),
            #[cfg(target_os = "macos")]
            access: macos::Access::default(),
        }
    }
    #[cfg(feature = "online")]
    pub fn requires_unlock(message: &str) -> bool {
        #[cfg(target_os = "macos")]
        return message == macos::KEYCHAIN;
        #[cfg(not(target_os = "macos"))]
        {
            let _ = message;
            false
        }
    }
    pub fn system() -> Self {
        Self::new(Backend::System)
    }
    pub fn in_memory() -> Self {
        Self::new(Backend::Memory(HashMap::new()))
    }

    /// Only explicit user edits mark a library dirty. Imports, refresh tokens and
    /// Route device bookkeeping must not feed back into another upload.
    pub fn change_serial(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }
    fn edited(&self, key: &LoginKey) {
        if !key.0.starts_with("rift-reign-v1-") && !key.0.starts_with("protected-key-") {
            self.changes.fetch_add(1, Ordering::Release);
        }
    }

    /// A scoped handle shares the system-protected wrapping key only for the
    /// duration of this operation, including commit or rollback.
    #[cfg(feature = "online")]
    pub fn sync_scope(&self, interactive: bool) -> Self {
        #[cfg(target_os = "macos")]
        return Self {
            access: self.access.batch(interactive),
            ..self.clone()
        };
        #[cfg(not(target_os = "macos"))]
        {
            let _ = interactive;
            self.clone()
        }
    }

    fn read_raw(
        &self,
        backend: &Backend,
        key: &LoginKey,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        match backend {
            Backend::Memory(m) => Ok(m.get(&key.0).cloned()),
            #[cfg(target_os = "macos")]
            Backend::System => self.access.read(key),
            #[cfg(not(target_os = "macos"))]
            Backend::System => os::read(key),
        }
    }
    fn write_raw(
        &self,
        backend: &mut Backend,
        key: &LoginKey,
        bytes: Option<Zeroizing<Vec<u8>>>,
    ) -> Result<(), String> {
        match backend {
            Backend::Memory(m) => {
                match bytes {
                    Some(v) => {
                        m.insert(key.0.clone(), v);
                    }
                    None => {
                        m.remove(&key.0);
                    }
                }
                Ok(())
            }
            #[cfg(target_os = "macos")]
            Backend::System => self.access.write(key, bytes.as_deref().map(Vec::as_slice)),
            #[cfg(not(target_os = "macos"))]
            Backend::System => match bytes {
                Some(data) => os::write(key, &data),
                None => os::delete(key),
            },
        }
    }

    pub fn stored_login(&self, key: &LoginKey) -> Result<Option<StoredLogin>, String> {
        let guard = self.inner.lock().map_err(|_| "凭据存储不可用".to_owned())?;
        let value = self.read_raw(&guard, key)?;
        let Some(bytes) = value else { return Ok(None) };
        serde_json::from_slice(&bytes)
            .map(|login| Some(StoredLogin(login)))
            .map_err(|_| "无法解析保存的登录信息".to_owned())
    }

    pub fn load(&self, key: &LoginKey) -> Result<Option<SessionAuth>, String> {
        let Some(StoredLogin(mut login)) = self.stored_login(key)? else {
            return Ok(None);
        };
        Ok(Some(SessionAuth {
            username: std::mem::take(&mut login.username),
            password: std::mem::take(&mut login.password),
            token: std::mem::take(&mut login.token),
            ..Default::default()
        }))
    }

    pub fn save(&self, key: &LoginKey, auth: &SessionAuth) -> Result<(), String> {
        if auth.password.is_empty() {
            return Err("无法保存空凭据".into());
        }
        self.save_login(
            key,
            &StoredLogin(Login {
                username: auth.username.clone(),
                password: auth.password.clone(),
                token: auth.token.clone(),
            }),
        )
    }

    pub fn save_login(&self, key: &LoginKey, login: &StoredLogin) -> Result<(), String> {
        let bytes = Zeroizing::new(
            serde_json::to_vec(&login.0).map_err(|_| "无法编码认证信息".to_owned())?,
        );
        let mut guard = self.inner.lock().map_err(|_| "凭据存储不可用".to_owned())?;
        self.write_raw(&mut guard, key, Some(bytes))?;
        self.edited(key);
        Ok(())
    }

    /// Read only the slots relevant to an explicitly requested duplicate. Nothing
    /// is written here, and secrets never pass through the editable draft.
    pub fn duplicate_logins(
        &self,
        source: &ConnectionProfile,
        dest: &ConnectionProfile,
        copy_primary: bool,
    ) -> Result<Vec<(LoginKey, StoredLogin)>, String> {
        if source.kind() != dest.kind() || source.id == dest.id {
            return Err("只能复制到同协议的新连接".into());
        }
        let mut result = Vec::new();
        let mut copy = |from: Option<LoginKey>, to: Option<LoginKey>| -> Result<(), String> {
            if let (Some(from), Some(to)) = (from, to)
                && let Some(mut login) = self.stored_login(&from)?
            {
                // Older S3 profiles may keep just the access ID in the profile.
                // Move it into the new vault entry rather than the new TOML.
                if let ConnectionConfig::S3(cfg) = &source.config
                    && login.0.username.is_empty()
                    && let Some(id) = &cfg.access_key_id
                {
                    login.0.username.clone_from(id);
                }
                result.push((to, login));
            }
            Ok(())
        };
        match (&source.config, &dest.config) {
            (ConnectionConfig::Ssh(a), ConnectionConfig::Ssh(b)) => {
                if copy_primary {
                    copy(LoginKey::ssh_password(source), LoginKey::ssh_password(dest))?;
                }
                if a.auth == b.auth {
                    copy(
                        LoginKey::ssh_passphrase(source),
                        LoginKey::ssh_passphrase(dest),
                    )?;
                }
            }
            // Legacy SFTP has a single slot for a password OR a key passphrase.
            (ConnectionConfig::Sftp(a), ConnectionConfig::Sftp(b))
                if a.auth != b.auth
                    && (matches!(a.auth, SshAuth::PrivateKey { .. })
                        || matches!(b.auth, SshAuth::PrivateKey { .. })) => {}
            (ConnectionConfig::Smb(_), ConnectionConfig::Smb(b)) if b.username.is_none() => {}
            _ if copy_primary => copy(LoginKey::for_profile(source), LoginKey::for_profile(dest))?,
            _ => {}
        }
        Ok(result)
    }

    /// Password-only operations for the SSH editor, without exposing saved
    /// secrets to the text controls or the serializable form.
    pub fn read_password(&self, key: &LoginKey) -> Result<Option<Zeroizing<String>>, String> {
        Ok(self
            .stored_login(key)?
            .map(|mut record| Zeroizing::new(std::mem::take(&mut record.0.password))))
    }

    pub fn set_password(&self, key: &LoginKey, password: &str) -> Result<(), String> {
        if password.is_empty() || password.contains(['\0', '\n', '\r']) {
            return Err("登录密码不能为空或包含换行".into());
        }
        self.save_login(key, &StoredLogin::new("", password, "")?)
    }

    pub fn forget(&self, key: &LoginKey) -> Result<(), String> {
        let mut guard = self.inner.lock().map_err(|_| "凭据存储不可用".to_owned())?;
        self.write_raw(&mut guard, key, None)?;
        self.edited(key);
        Ok(())
    }

    /// Listing cards needs only an availability flag, even for a password plus a key.
    pub fn contains_profile(&self, p: &ConnectionProfile) -> Result<bool, String> {
        let keys = if p.kind() == rift_core::ProtocolKind::Ssh {
            vec![LoginKey::ssh_password(p), LoginKey::ssh_passphrase(p)]
        } else {
            vec![LoginKey::for_profile(p)]
        };
        let guard = self.inner.lock().map_err(|_| "凭据存储不可用".to_owned())?;
        for key in keys.into_iter().flatten() {
            let found = match &*guard {
                Backend::Memory(map) => map.contains_key(&key.0),
                #[cfg(target_os = "macos")]
                Backend::System => self.access.contains(&key)?,
                #[cfg(not(target_os = "macos"))]
                Backend::System => os::contains(&key)?,
            };
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn forget_profile(&self, p: &ConnectionProfile) -> Result<(), String> {
        if let Some(key) = LoginKey::for_profile(p) {
            self.forget(&key)?;
        }
        if matches!(p.config, ConnectionConfig::Ssh(_)) {
            for kind in ["key", "password"] {
                if let Some(key) = LoginKey::for_ssh_prompt(p, kind) {
                    self.forget(&key)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod os {
    use super::*;
    use keyring::{Entry, Error};
    fn problem(error: Error) -> String {
        // Surface OS status only. A keyring error's debug/display payload
        // can contain private attributes or raw credential bytes.
        #[cfg(target_os = "macos")]
        if let Error::PlatformFailure(cause) | Error::NoStorageAccess(cause) = &error
            && let Some(status) = cause.downcast_ref::<security_framework::base::Error>()
        {
            return match status.code() {
                -67034 => "磁盘上的应用已更新。请重新打开新版 Rift 后再连接".into(),
                -128 => "已取消钥匙串授权。重新连接可再次请求访问".into(),
                -25308 => "macOS 暂不允许弹出钥匙串授权。请解锁屏幕并在前台重新连接".into(),
                -25293 => "未获钥匙串访问权限。请重新连接并在系统提示中授权".into(),
                code => format!("无法访问 macOS 钥匙串（系统错误 {code}），请检查解锁状态和权限"),
            };
        }
        let _ = error;
        format!("无法访问{STORE_NAME}，请检查解锁状态和访问权限")
    }

    #[cfg(all(test, target_os = "macos"))]
    #[test]
    fn keychain_advice_distinguishes_replaced_apps_from_denied_prompts() {
        for (code, hint) in [
            (-67034, "新版"),
            (-128, "取消"),
            (-25308, "前台"),
            (-25293, "权限"),
            (-25291, "-25291"),
        ] {
            let reason = security_framework::base::Error::from_code(code);
            assert!(problem(keyring::macos::decode_error(reason)).contains(hint));
        }
        let private = b"private-value".to_vec();
        assert!(!problem(Error::BadEncoding(private)).contains("private-value"));
    }
    fn item(key: &LoginKey) -> Result<Entry, String> {
        Entry::new(SERVICE, &key.0).map_err(problem)
    }

    // The macOS keyring backend implements get_attributes by reading the
    // secret. Query only metadata in the same user keychain instead. A list
    // refresh must not request password access for every connection.
    #[cfg(target_os = "macos")]
    pub(super) fn contains(key: &LoginKey) -> Result<bool, String> {
        use security_framework::item::{ItemClass, ItemSearchOptions};
        use security_framework::os::macos::keychain::{SecKeychain, SecPreferencesDomain};
        let user = SecKeychain::default_for_domain(SecPreferencesDomain::User)
            .map_err(|e| problem(keyring::macos::decode_error(e)))?;
        match ItemSearchOptions::new()
            .keychains(&[user])
            .class(ItemClass::generic_password())
            .service(SERVICE)
            .account(&key.0)
            .load_attributes(true)
            .load_data(false)
            .search()
            .map_err(keyring::macos::decode_error)
        {
            Ok(items) => Ok(!items.is_empty()),
            Err(Error::NoEntry) => Ok(false),
            Err(e) => Err(problem(e)),
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    pub(super) fn contains(key: &LoginKey) -> Result<bool, String> {
        match item(key)?.get_attributes() {
            Ok(_) => Ok(true),
            Err(Error::NoEntry) => Ok(false),
            Err(e) => Err(problem(e)),
        }
    }

    pub(super) fn read(key: &LoginKey) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        match item(key)?.get_secret() {
            Ok(data) => Ok(Some(Zeroizing::new(data))),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(problem(e)),
        }
    }
    #[cfg(any(test, not(target_os = "macos")))]
    pub(super) fn write(key: &LoginKey, data: &[u8]) -> Result<(), String> {
        item(key)?.set_secret(data).map_err(problem)
    }
    pub(super) fn delete(key: &LoginKey) -> Result<(), String> {
        match item(key)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(problem(e)),
        }
    }
}
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod os {
    use super::*;
    pub(super) fn contains(_: &LoginKey) -> Result<bool, String> {
        Err("平台暂不支持系统凭据存储".into())
    }
    pub(super) fn read(_: &LoginKey) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        Err("平台暂不支持系统凭据存储".into())
    }
    pub(super) fn write(_: &LoginKey, _: &[u8]) -> Result<(), String> {
        Err("平台暂不支持系统凭据存储".into())
    }
    pub(super) fn delete(_: &LoginKey) -> Result<(), String> {
        Err("平台暂不支持系统凭据存储".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rift_core::parse_quick_uri;
    #[test]
    fn duplicating_with_a_different_private_key_never_reuses_its_passphrase() {
        let vault = CredentialVault::in_memory();
        for uri in ["ssh://dev@build.example", "sftp://dev@build.example/files"] {
            let mut original = parse_quick_uri(uri).unwrap();
            let change_key = |profile: &mut ConnectionProfile, path: &str| {
                let auth = match &mut profile.config {
                    ConnectionConfig::Ssh(c) => &mut c.auth,
                    ConnectionConfig::Sftp(c) => &mut c.auth,
                    _ => unreachable!(),
                };
                *auth = SshAuth::PrivateKey {
                    key_path: path.into(),
                    has_passphrase: true,
                };
            };
            change_key(&mut original, "first");
            let slot = LoginKey::ssh_passphrase(&original)
                .or_else(|| LoginKey::for_profile(&original))
                .unwrap();
            vault.set_password(&slot, "for first key").unwrap();
            let mut copy = original.clone();
            copy.id.push_str("-copy");
            assert_eq!(
                vault
                    .duplicate_logins(&original, &copy, true)
                    .unwrap()
                    .len(),
                1
            );
            change_key(&mut copy, "second");
            assert!(
                vault
                    .duplicate_logins(&original, &copy, true)
                    .unwrap()
                    .is_empty()
            );
            assert!(!vault.contains_profile(&copy).unwrap());
            assert!(vault.duplicate_logins(&original, &original, true).is_err());
        }
    }

    #[test]
    fn scoped_credentials_do_not_follow_endpoint_changes_or_serialize_trust() {
        let vault = CredentialVault::in_memory();
        let mut p = parse_quick_uri("s3://bucket/dir?endpoint=https://s3.example.net").unwrap();
        let key = LoginKey::for_profile(&p).unwrap();
        let auth = SessionAuth {
            username: "only-in-vault".into(),
            password: "secret".into(),
            token: "short-term".into(),
            trusted_fingerprint: "never-trust-on-load".into(),
        };
        vault.save(&key, &auth).unwrap();
        p.name = "renamed".into();
        let saved = vault
            .load(&LoginKey::for_profile(&p).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(saved.username, auth.username);
        assert_eq!(saved.password, auth.password);
        assert_eq!(saved.token, auth.token);
        assert!(saved.trusted_fingerprint.is_empty());
        if let ConnectionConfig::S3(c) = &mut p.config {
            c.endpoint = Some("https://other.example.net".into());
        }
        assert!(
            vault
                .load(&LoginKey::for_profile(&p).unwrap())
                .unwrap()
                .is_none()
        );
        vault.forget(&key).unwrap();
        assert!(vault.load(&key).unwrap().is_none());
    }
}

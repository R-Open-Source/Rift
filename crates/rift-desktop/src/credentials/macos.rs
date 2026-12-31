//! One Keychain item protects the private, device-local Rift store. The OS
//! decides whether to release it. A background pass never opens a system UI.
use super::*;
use rift_library::crypto;
use security_framework::os::macos::keychain::SecKeychain;
use std::{
    fs::{self, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};

// On macOS data_local_dir and config_dir are both Application Support.
// Creating the new product directory next to an older rtermx installation
// would hide its connections.toml and settings.toml on the next launch.
pub(super) fn data_directory() -> Result<PathBuf, String> {
    let mut base = rift_core::ProfileStore::default_config_path().ok_or(IO)?;
    base.pop();
    Ok(base)
}

type Key = Zeroizing<[u8; 32]>;
type Batch = Arc<Mutex<Option<Key>>>;
const ROOT_ACCOUNT: &str = "rift-local-protection-v1";
const BUSY: &str = "本机凭据库正在使用，请稍后重试";
const INVALID: &str = "本机凭据校验失败，已保留原数据";
// Availability checks run in both editions, including before a user
// signs in. Only the Online account page offers explicit sync actions.
pub(super) const KEYCHAIN: &str = "macOS 钥匙串需要授权，请解锁后重试";
const IO: &str = "无法读写本机加密凭据，请检查磁盘和权限";

// SecKeychainSetUserInteractionAllowed is process-wide, not a per-query
// property of the file-based login Keychain. Serialize changes, do not carry
// a guard over an await, and respect an already non-interactive process.
static SYSTEM: Mutex<()> = Mutex::new(());
fn keychain<T>(interactive: bool, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let _serial = SYSTEM.lock().map_err(|_| BUSY)?;
    let _quiet = if !interactive && SecKeychain::user_interaction_allowed().map_err(|_| KEYCHAIN)? {
        Some(SecKeychain::disable_user_interaction().map_err(|_| KEYCHAIN)?)
    } else {
        None
    };
    f().map_err(|e| {
        if interactive || e == INVALID {
            e
        } else {
            KEYCHAIN.into()
        }
    })
}

#[derive(Clone)]
pub(super) struct Access {
    interactive: bool,
    key: Option<Batch>,
    #[cfg(test)]
    fixture: Option<Arc<tests::Fixture>>,
}
impl Default for Access {
    fn default() -> Self {
        Self {
            interactive: true,
            key: None,
            #[cfg(test)]
            fixture: None,
        }
    }
}

impl Access {
    #[cfg(any(feature = "online", test))]
    pub(super) fn batch(&self, interactive: bool) -> Self {
        Self {
            interactive,
            key: Some(Arc::default()),
            #[cfg(test)]
            fixture: self.fixture.clone(),
        }
    }
    fn storage(&self) -> Result<Local<'_>, String> {
        #[cfg(test)]
        if let Some(test) = &self.fixture {
            return Local::new(test.tmp.path().join("credentials"), self);
        }
        Local::new(data_directory()?.join("credentials-v1"), self)
    }
    pub(super) fn contains(&self, slot: &LoginKey) -> Result<bool, String> {
        let local = self.storage()?;
        if local.present(slot)? {
            return Ok(true);
        }
        keychain(false, || os::contains(slot))
    }
    pub(super) fn read(&self, slot: &LoginKey) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
        let local = self.storage()?;
        if local.present(slot)? {
            return local.load(slot).map(Some);
        }
        // Pre-0.5.1 items may have distinct ACLs. Never mistake a denied
        // read for a blank login. Preserve the legacy record on migration.
        let old = keychain(self.interactive, || os::read(slot))?;
        if let Some(value) = &old {
            local.save(slot, value)?;
        }
        Ok(old)
    }
    pub(super) fn write(&self, slot: &LoginKey, value: Option<&[u8]>) -> Result<(), String> {
        let local = self.storage()?;
        if let Some(data) = value {
            local.save(slot, data)
        } else {
            // Explicit removal covers both formats. Fail before removing
            // the current copy if the legacy Keychain item can't be removed.
            let present = local.present(slot)?;
            if present {
                local.load(slot)?;
            }
            if keychain(false, || os::contains(slot))? {
                keychain(self.interactive, || os::delete(slot))?;
                if keychain(false, || os::contains(slot))? {
                    return Err("未能移除旧版钥匙串记录，已保留本机凭据".into());
                }
            }
            if present {
                fs::remove_file(local.path(slot)).map_err(|_| IO)?;
            }
            Ok(())
        }
    }
}

struct Local<'a> {
    dir: PathBuf,
    access: &'a Access,
    _lock: File,
}

impl<'a> Local<'a> {
    fn new(dir: PathBuf, access: &'a Access) -> Result<Self, String> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|_| IO)?;
        let meta = dir.symlink_metadata().map_err(|_| IO)?;
        if !meta.is_dir() || meta.permissions().mode() & 0o077 != 0 {
            return Err(IO.into());
        }
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(dir.join(".lock"))
            .map_err(|_| IO)?;
        lock.try_lock().map_err(|_| BUSY)?;
        Ok(Self {
            dir,
            access,
            _lock: lock,
        })
    }
    fn path(&self, slot: &LoginKey) -> PathBuf {
        self.dir
            .join(format!("{:x}.sealed", Sha256::digest(slot.0.as_bytes())))
    }
    fn present(&self, slot: &LoginKey) -> Result<bool, String> {
        match self.path(slot).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Ok(m) if m.is_file() && m.len() <= 2 * 1024 * 1024 => Ok(true),
            _ => Err(INVALID.into()),
        }
    }
    fn with_key<T>(
        &self,
        create: bool,
        f: impl FnOnce(&[u8; 32]) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut batch = self
            .access
            .key
            .as_ref()
            .map(|b| b.lock())
            .transpose()
            .map_err(|_| BUSY)?;
        if let Some(key) = batch.as_deref().and_then(Option::as_ref) {
            return f(key);
        }
        let key = self.root_key(create)?;
        let result = f(&key);
        if let Some(cache) = batch.as_deref_mut() {
            *cache = Some(key)
        }
        result
    }
    fn root_key(&self, create: bool) -> Result<Key, String> {
        let root = LoginKey(ROOT_ACCOUNT.into());
        #[cfg(test)]
        let root = if let Some(test) = &self.access.fixture {
            test.reads.fetch_add(1, Ordering::Relaxed);
            test.root.clone()
        } else {
            root
        };
        let interactive = self.access.interactive;
        if let Some(bytes) = keychain(interactive, || os::read(&root))? {
            return Ok(Zeroizing::new(
                bytes.as_slice().try_into().map_err(|_| INVALID)?,
            ));
        }
        if !create
            || !fs::read_dir(&self.dir)
                .map_err(|_| IO)?
                .all(|entry| entry.is_ok_and(|e| e.file_name() == ".lock"))
        {
            return Err("本机保护密钥缺失，已停止访问并保留加密凭据".into());
        }
        let key = Zeroizing::new(crypto::random_key().map_err(|_| IO)?);
        keychain(interactive, || {
            // Never use set_secret here: creating a store must never replace an
            // existing wrapping key (including on an unexpected concurrent create).
            use security_framework::os::macos::keychain::SecPreferencesDomain;
            SecKeychain::default_for_domain(SecPreferencesDomain::User)
                .and_then(|user| user.add_generic_password(SERVICE, &root.0, &key[..]))
                .map_err(|_| "无法新建本机保护密钥，请确认钥匙串可用")?;
            if !os::read(&root)?.is_some_and(|b| b.as_slice() == key.as_slice()) {
                return Err(INVALID.into());
            }
            Ok(key)
        })
    }
    fn load(&self, slot: &LoginKey) -> Result<Zeroizing<Vec<u8>>, String> {
        let sealed = fs::read_to_string(self.path(slot)).map_err(|_| IO)?;
        self.with_key(false, |secret| {
            let login: Login = crypto::open(secret, &format!("rift/local/v1/{}", slot.0), &sealed)
                .map_err(|_| INVALID)?;
            serde_json::to_vec(&login)
                .map(Zeroizing::new)
                .map_err(|_| INVALID.into())
        })
    }
    fn save(&self, slot: &LoginKey, data: &[u8]) -> Result<(), String> {
        let login: Login = serde_json::from_slice(data).map_err(|_| INVALID)?;
        let existing = self.present(slot)?;
        let sealed = self.with_key(!existing, |secret| {
            let context = format!("rift/local/v1/{}", slot.0);
            if existing {
                let old = fs::read_to_string(self.path(slot)).map_err(|_| IO)?;
                let _: Login = crypto::open(secret, &context, &old).map_err(|_| INVALID)?;
            }
            crypto::seal(secret, &context, &login).map_err(|_| IO.into())
        })?;
        if sealed.len() > 2 * 1024 * 1024 {
            return Err("凭据超过本机存储上限".into());
        }
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir).map_err(|_| IO)?;
        temp.write_all(sealed.as_bytes())
            .and_then(|_| temp.as_file().sync_all())
            .map_err(|_| IO)?;
        temp.persist(self.path(slot)).map_err(|_| IO)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;

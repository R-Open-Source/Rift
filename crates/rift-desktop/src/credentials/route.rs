//! The process mutex in rift-account also needs a desktop interprocess lock.
//! Mobile hosts own one foreground app process. Never lock or write a user
//! directory for a test vault.
use super::*;
use std::{
    fs::{self, File},
    path::PathBuf,
};

impl CredentialVault {
    fn route_directory(&self) -> Result<Option<PathBuf>, String> {
        let backend = self.inner.lock().map_err(|_| "凭据存储不可用")?;
        if matches!(&*backend, Backend::Memory(_)) {
            return Ok(None);
        }
        #[cfg(target_os = "macos")]
        let base = macos::data_directory()?;
        #[cfg(not(target_os = "macos"))]
        let base = directories::ProjectDirs::from("io", "AyasukaRan", "rift")
            .ok_or("无法定位设备目录")?
            .data_local_dir()
            .to_owned();
        Ok(Some(base.join("reign")))
    }

    pub fn lock_route(&self) -> Result<Option<File>, String> {
        let Some(dir) = self.route_directory()? else {
            return Ok(None);
        };
        fs::create_dir_all(&dir).map_err(|_| "无法创建设备目录")?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(dir.join("route.lock"))
            .map_err(|_| "无法打开设备锁")?;
        lock.try_lock()
            .map_err(|_| "另一窗口正在更新服务器配置，请稍后重试")?;
        Ok(Some(lock))
    }

    /// Windows Credential Manager limits a single blob to 2560 bytes. Store
    /// the wrapping key there, and only the authenticated ciphertext locally.
    /// Keep the file in LocalAppData, not the roaming settings directory.
    pub fn read_route_device(&self, slot: &str) -> Result<Option<Zeroizing<String>>, String> {
        #[cfg(windows)]
        if let Some(dir) = self.route_directory()? {
            return local::read(self, &dir, slot);
        }
        self.read_password(&LoginKey::reign(slot))
    }

    pub fn save_route_device(&self, slot: &str, value: &str) -> Result<(), String> {
        #[cfg(windows)]
        if let Some(dir) = self.route_directory()? {
            return local::write(self, &dir, slot, value);
        }
        self.set_password(&LoginKey::reign(slot), value)
    }
}

#[cfg(any(windows, test))]
mod local {
    use super::*;
    use rift_library::crypto;
    use std::{io::Write, path::Path};
    const STATE: &str = "device.v1";
    const PROBLEM: &str = "无法保存 Route 设备身份，请检查系统凭据库和本机存储";
    fn wrap(vault: &CredentialVault, create: bool) -> Result<Zeroizing<[u8; 32]>, String> {
        let id = LoginKey::reign("route-wrap-v1");
        if let Some(value) = vault.read_password(&id)? {
            return serde_json::from_str(&value)
                .map(Zeroizing::new)
                .map_err(|_| PROBLEM.to_owned());
        }
        if !create {
            return Err(PROBLEM.to_owned());
        }
        let key = Zeroizing::new(crypto::random_key().map_err(|_| PROBLEM)?);
        let text = Zeroizing::new(serde_json::to_string(&*key).map_err(|_| PROBLEM)?);
        vault.set_password(&id, &text)?;
        Ok(key)
    }
    pub(super) fn read(
        vault: &CredentialVault,
        dir: &Path,
        slot: &str,
    ) -> Result<Option<Zeroizing<String>>, String> {
        let file = dir.join(STATE);
        match fs::symlink_metadata(&file) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(m) if m.is_file() && m.len() <= 64 * 1024 => {}
            _ => return Err(PROBLEM.to_owned()),
        }
        let encoded = fs::read_to_string(file).map_err(|_| PROBLEM)?;
        let key = wrap(vault, false)?;
        crypto::open::<String>(&key, slot, &encoded)
            .map(|v| Some(Zeroizing::new(v)))
            .map_err(|_| PROBLEM.to_owned())
    }
    pub(super) fn write(
        vault: &CredentialVault,
        dir: &Path,
        slot: &str,
        value: &str,
    ) -> Result<(), String> {
        let target = dir.join(STATE);
        let key = wrap(vault, !target.try_exists().map_err(|_| PROBLEM)?)?;
        let data = crypto::seal(&key, slot, &value).map_err(|_| PROBLEM)?;
        let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|_| PROBLEM)?;
        file.write_all(data.as_bytes())
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| PROBLEM)?;
        file.persist(target).map_err(|_| PROBLEM)?;
        Ok(())
    }
    #[test]
    fn protected_route_record_fits_long_links_and_fails_closed() {
        let vault = CredentialVault::in_memory();
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let raw = "test-link".repeat(500);
        assert!(read(&vault, dir, "slot").unwrap().is_none());
        write(&vault, dir, "slot", "first").unwrap();
        write(&vault, dir, "slot", &raw).unwrap();
        assert!(
            !fs::read_to_string(dir.join(STATE))
                .unwrap()
                .contains("test-link")
        );
        assert!(read(&vault, dir, "slot").unwrap().unwrap().as_str() == raw);
        assert!(read(&vault, dir, "other").is_err());
        assert!(read(&CredentialVault::in_memory(), dir, "slot").is_err());
        fs::write(dir.join(STATE), "damaged").unwrap();
        assert!(read(&vault, dir, "slot").is_err());
    }
}

//! Key generation and private key import are local. The passphrase
//! never travels through command-line arguments or the environment.
use crate::{CredentialVault, LoginKey};
use rift_library::crypto;
use ssh_key::{
    Algorithm, LineEnding, PrivateKey, PublicKey, getrandom::SysRng, rand_core::UnwrapErr,
};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const WRAPPED: &str = "RIFT LOCAL SSH KEY 1\n";

pub(crate) fn read_private(
    path: &Path,
    vault: &CredentialVault,
) -> Result<Zeroizing<String>, String> {
    let file = read_limited(path, 2 * 1024 * 1024)?;
    let Some(data) = file.strip_prefix(WRAPPED) else {
        if file.len() > 1024 * 1024 {
            return Err("私钥文件超过大小限制".into());
        }
        return Ok(file);
    };
    let secret = vault
        .read_password(&LoginKey::local_key(path))?
        .ok_or("无法解锁本机保存的同步密钥")?;
    let key =
        Zeroizing::new(serde_json::from_str::<[u8; 32]>(&secret).map_err(|_| "设备密钥无效")?);
    let private =
        crypto::open::<String>(&key, "rift/local/ssh/v1", data).map_err(|_| "无法验证同步密钥")?;
    Ok(Zeroizing::new(private))
}

pub fn public_companion(key: &Path) -> PathBuf {
    let mut path = key.as_os_str().to_owned();
    path.push(".pub");
    path.into()
}

pub fn read_public_key(key: &Path) -> Result<String, String> {
    let path = public_companion(key);
    if path
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        // Copying the public key never writes next to an external key.
        let raw = read_private(key, &CredentialVault::system())?;
        return derive_public(&raw).ok_or_else(|| "找不到配对公钥，无法从此私钥直接读取".into());
    }
    if !path
        .symlink_metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() <= 65536)
    {
        return Err("找不到配对的 .pub 公钥文件".into());
    }
    let mut text = String::new();
    File::open(path)
        .and_then(|file| file.take(65537).read_to_string(&mut text))
        .map_err(|_| "无法读取公钥")?;
    let text = text.trim();
    if text.contains(['\r', '\n']) || text.len() > 65536 {
        return Err("公钥格式无效".into());
    }
    PublicKey::from_openssh(text)
        .and_then(|pk| pk.to_openssh())
        .map_err(|_| "公钥格式无效".into())
}

pub fn generate_key(directory: &Path, name: &str, password: &str) -> Result<PathBuf, String> {
    save_keypair(directory, name, password, |name| {
        let mut key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)
            .map_err(|_| "无法生成 Ed25519 密钥")?;
        key.set_comment(name);
        // OpenSSH represents an empty passphrase by omitting encryption.
        // Whitespace is meaningful in a nonempty passphrase.
        let private = if password.is_empty() {
            key.to_openssh(LineEnding::LF).map_err(|_| "无法编码私钥")?
        } else {
            key.encrypt(&mut SysRng, password.as_bytes())
                .and_then(|s| s.to_openssh(LineEnding::LF))
                .map_err(|_| "无法加密私钥")?
        };
        let public_bytes = key.public_key().to_openssh().map_err(|_| "无法编码公钥")? + "\n";
        Ok(KeyFiles {
            private,
            public: public_bytes,
            certificate: None,
        })
    })
}

struct KeyFiles {
    private: Zeroizing<String>,
    public: String,
    certificate: Option<String>,
}

/// Not serializable or printable. An unmodified file is referenced in place.
/// A paste or an edited set creates new files only inside the application.
#[derive(Default, Clone)]
pub struct SshKeyImport {
    pub private: Zeroizing<String>,
    pub public: String,
    pub certificate: String,
    source: Option<PathBuf>,
}

fn read_limited(path: &Path, limit: u64) -> Result<Zeroizing<String>, String> {
    if !path
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= limit)
    {
        return Err("密钥文件不可读或超过大小限制".into());
    }
    let mut text = Zeroizing::new(String::new());
    File::open(path)
        .and_then(|f| f.take(limit + 1).read_to_string(&mut text))
        .map_err(|_| "无法读取密钥文件")?;
    if text.len() as u64 > limit {
        return Err("密钥文件超过大小限制".into());
    }
    Ok(text)
}

fn companion(path: &Path) -> Result<String, String> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Ok(m) if m.is_file() => {}
        _ => return Err("无法读取配套公钥或证书文件".into()),
    }
    let text = read_limited(path, 65536)?;
    // Do not populate an unmasked field with the contents of a misnamed file.
    let value = text.trim();
    if value.contains(['\n', '\r', '\0'])
        || value.contains("PRIVATE KEY")
        || !(value.starts_with("ssh-") || value.starts_with("ecdsa-") || value.starts_with("sk-"))
    {
        return Err("配套公钥或证书格式不正确".into());
    }
    Ok(value.to_owned())
}

fn derive_public(raw: &str) -> Option<String> {
    // An OpenSSH envelope exposes the public part without a passphrase.
    if raw.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") {
        let key = PrivateKey::from_openssh(raw).ok()?;
        let mut public = key.public_key().clone();
        public.set_comment("");
        return public.to_openssh().ok();
    }
    rift_ssh::public_key_from_identity(raw).ok()
}

/// Public metadata only. The private file is never kept by the card.
#[derive(PartialEq, Eq)]
pub struct SshKeyDetails {
    pub public: String,
    pub fingerprint: Option<String>,
    pub certificate: String,
    pub algorithm: String,
    pub encrypted: bool,
}

pub fn key_requires_passphrase(path: &Path) -> Result<bool, String> {
    let raw = read_private(path, &CredentialVault::system())?;
    rift_ssh::requires_passphrase(&raw).map_err(|e| e.to_string())
}

impl SshKeyImport {
    pub fn details(&self) -> Result<SshKeyDetails, String> {
        let encrypted = rift_ssh::requires_passphrase(&self.private).map_err(|e| e.to_string())?;
        let public = if self.public.is_empty() {
            None // An encrypted PEM without a .pub file has no visible public part.
        } else {
            let parsed = PublicKey::from_openssh(&self.public).map_err(|_| "公钥格式无效")?;
            if let Some(raw) = derive_public(&self.private) {
                let own = PublicKey::from_openssh(&raw).map_err(|_| "无法识别私钥对应的公钥")?;
                if parsed.key_data() != own.key_data() {
                    return Err("公钥与私钥不匹配".into());
                }
            }
            Some(parsed)
        };
        let certificate = if self.certificate.is_empty() {
            String::new()
        } else {
            let cert = ssh_key::Certificate::from_openssh(&self.certificate)
                .map_err(|_| "用户证书格式无效")?;
            if public
                .as_ref()
                .is_some_and(|p| cert.public_key() != p.key_data())
            {
                return Err("证书与公钥不匹配".into());
            }
            cert.to_openssh().map_err(|_| "无法显示用户证书")?
        };
        let algorithm = match public.as_ref().map(|k| k.algorithm()) {
            Some(Algorithm::Ed25519) => "Ed25519".into(),
            Some(Algorithm::Rsa { .. }) => "RSA".into(),
            Some(kind) => kind.to_string(),
            None => "PEM".into(),
        };
        Ok(SshKeyDetails {
            public: public
                .as_ref()
                .map(|k| k.to_openssh())
                .transpose()
                .map_err(|_| "无法显示公钥")?
                .unwrap_or_default(),
            fingerprint: public.map(|k| k.fingerprint(ssh_key::HashAlg::Sha256).to_string()),
            algorithm,
            encrypted,
            certificate,
        })
    }

    pub fn from_file(path: &Path) -> Result<Self, String> {
        Self::from_vault_file(path, &CredentialVault::system())
    }
    pub(crate) fn from_vault_file(path: &Path, vault: &CredentialVault) -> Result<Self, String> {
        let private = read_private(path, vault)?;
        let private = normalize_key(&private)?;
        let mut public = companion(&public_companion(path))?;
        if public.is_empty() {
            public = derive_public(&private).unwrap_or_default();
        }
        Ok(Self {
            private,
            public,
            certificate: companion(&rift_ssh::certificate_companion(path))?,
            source: Some(path.to_owned()),
        })
    }

    #[cfg(feature = "online")]
    pub(crate) fn save_protected(
        directory: &Path,
        name: &str,
        key: &rift_library::KeyMaterial,
        wrap: &[u8; 32],
    ) -> Result<PathBuf, String> {
        let private = normalize_key(&key.private)?;
        let file = Self {
            private,
            public: key.public.clone(),
            certificate: key.certificate.clone(),
            source: None,
        };
        let details = file.details()?;
        // The server cannot select a local filename. Never materialize an
        // unprotected private key, not even in staging or during rollback.
        let ciphertext = crypto::seal(wrap, "rift/local/ssh/v1", &*file.private)
            .map_err(|_| "无法保护导入的私钥")?;
        save_keypair(directory, name, "", |_| {
            Ok(KeyFiles {
                private: Zeroizing::new(format!("{WRAPPED}{ciphertext}")),
                public: if details.public.is_empty() {
                    String::new()
                } else {
                    details.public + "\n"
                },
                certificate: (!details.certificate.is_empty()).then(|| details.certificate + "\n"),
            })
        })
    }

    pub fn source(&self) -> Option<&Path> {
        self.source.as_deref()
    }
    pub fn detach(&mut self) {
        self.source = None;
    }

    fn prepare(self, name: &str, passphrase: &str) -> Result<(String, KeyFiles), String> {
        let private = normalize_key(&self.private)?;
        let derived = rift_ssh::import_public_key(&private, passphrase)?;
        let expected = PublicKey::from_openssh(&derived).map_err(|_| "无法生成配对公钥")?;
        let name = if name.trim().is_empty() {
            let fingerprint = expected.fingerprint(ssh_key::HashAlg::Sha256);
            let [a, b, c, d, e, f, ..] = fingerprint.as_bytes() else {
                return Err("无法生成密钥名称".into());
            };
            format!("id_{a:02x}{b:02x}{c:02x}{d:02x}{e:02x}{f:02x}")
        } else {
            name.trim().to_string()
        };
        let supplied = self.public.trim();
        let public = if supplied.is_empty() {
            format!("{derived} {name}\n")
        } else {
            if supplied.len() > 65536 || supplied.contains(['\n', '\r', '\0']) {
                return Err("请填写一行完整的 OpenSSH 公钥".into());
            }
            let parsed = PublicKey::from_openssh(supplied)
                .map_err(|_| "公钥格式无效，请填写 OpenSSH 公钥")?;
            if parsed.key_data() != expected.key_data() {
                return Err("公钥与私钥不匹配".into());
            }
            parsed.to_openssh().map_err(|_| "无法编码公钥")? + "\n"
        };
        let certificate = if self.certificate.trim().is_empty() {
            None
        } else {
            Some(
                rift_ssh::check_user_certificate(&self.certificate, &expected)?
                    .to_openssh()
                    .map_err(|_| "无法编码用户证书")?
                    + "\n",
            )
        };
        Ok((
            name,
            KeyFiles {
                private,
                public,
                certificate,
            },
        ))
    }

    pub fn save(self, directory: &Path, name: &str, passphrase: &str) -> Result<PathBuf, String> {
        if let Some(path) = self.source.clone() {
            let current = Self::from_file(&path)?;
            if self.private != current.private
                || self.public != current.public
                || self.certificate != current.certificate
                || path.file_name().is_none_or(|s| s != name)
            {
                return Err("密钥文件已变化，请重新选择".into());
            }
            self.prepare(name, passphrase)?;
            return Ok(path);
        }
        let (name, files) = self.prepare(name, passphrase)?;
        save_keypair(directory, &name, passphrase, |_| Ok(files))
    }
}

// Normalize line endings without ever serializing an unlocked key.
fn normalize_key(source: &str) -> Result<Zeroizing<String>, String> {
    if source.len() > 1024 * 1024 {
        return Err("私钥文件不能超过 1 MB".into());
    }
    let source = source.trim().trim_start_matches('\u{feff}').trim_start();
    if source.is_empty() {
        return Err("请输入私钥内容".into());
    }
    let mut private = Zeroizing::new(String::with_capacity(source.len() + 1));
    let mut lines = source
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let first = lines.next().ok_or("请输入私钥内容")?;
    let label = first
        .strip_prefix("-----BEGIN ")
        .and_then(|s| s.strip_suffix("-----"))
        .filter(|s| {
            matches!(
                *s,
                "OPENSSH PRIVATE KEY"
                    | "PRIVATE KEY"
                    | "ENCRYPTED PRIVATE KEY"
                    | "RSA PRIVATE KEY"
                    | "EC PRIVATE KEY"
            )
        })
        .ok_or("请粘贴含 BEGIN 和 END 的完整 OpenSSH 或 PEM 私钥")?;
    let footer = format!("-----END {label}-----");
    private.push_str(first);
    private.push('\n');
    let mut closed = false;
    for line in lines {
        if closed || line.starts_with("-----BEGIN ") {
            return Err("一次只能导入一份私钥，请移除多余内容".into());
        }
        if line == footer {
            closed = true;
        } else if label == "RSA PRIVATE KEY"
            && (line == "Proc-Type: 4,ENCRYPTED" || line.starts_with("DEK-Info: "))
        {
            // A PEM encryption header is separated from its body by a blank line.
            if line.starts_with("DEK-Info: ") {
                private.push_str(line);
                private.push_str("\n\n");
                continue;
            }
        } else if !line
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return Err("私钥内容含有无效字符或结束标记不匹配".into());
        }
        private.push_str(line);
        private.push('\n');
    }
    if !closed || private.len() > 1024 * 1024 {
        return Err("请检查私钥是否完整，大小不能超过 1 MB".into());
    }
    Ok(private)
}

fn save_keypair(
    directory: &Path,
    name: &str,
    password: &str,
    prepare: impl FnOnce(&str) -> Result<KeyFiles, String>,
) -> Result<PathBuf, String> {
    let name = name.trim();
    if name.is_empty()
        || name.len() > 160
        || name.starts_with(['.', '-'])
        || name.ends_with(".pub")
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || "._- ".contains(c))
    {
        return Err("请输入有效的密钥名称，不要包含路径".into());
    }
    if password.contains(['\n', '\r', '\0']) {
        return Err("保护口令不能包含换行或空字符".into());
    }
    if directory.is_symlink() {
        return Err("密钥目录不能是符号链接".into());
    }
    let failure = "无法写入密钥，请检查目录权限和剩余空间";
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(directory)
        .map_err(|_| failure)?;
    let path = directory.join(name);
    let public = public_companion(&path);
    let certificate = rift_ssh::certificate_companion(&path);
    let exists = "同名密钥已存在，请更换名称";
    if [&path, &public, &certificate]
        .iter()
        .any(|p| p.symlink_metadata().is_ok())
    {
        return Err(exists.into());
    }
    let files = prepare(name)?;
    let stage = |bytes: &[u8]| -> Result<tempfile::NamedTempFile, String> {
        let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|_| failure)?;
        file.write_all(bytes).map_err(|_| failure)?;
        file.as_file().sync_all().map_err(|_| failure)?;
        Ok(file)
    };
    let private_file = stage(files.private.as_bytes())?;
    let public_file = (!files.public.is_empty())
        .then(|| stage(files.public.as_bytes()))
        .transpose()?;
    let cert_file = files
        .certificate
        .as_deref()
        .map(|c| stage(c.as_bytes()))
        .transpose()?;
    // The private key is the commit point. Roll back only companions which
    // still refer to files created by this transaction.
    let mut created = Vec::new();
    for (dest, file) in [
        (&public, public_file),
        (&certificate, cert_file),
        (&path, Some(private_file)),
    ] {
        let Some(file) = file else { continue };
        match file.persist_noclobber(dest) {
            Ok(handle) => created.push((dest, handle)),
            Err(_) => {
                for (target, handle) in created {
                    if let Ok(ours) = same_file::Handle::from_file(handle)
                        && same_file::Handle::from_path(target).is_ok_and(|current| current == ours)
                    {
                        let _ = fs::remove_file(target);
                    }
                }
                return Err(failure.into());
            }
        }
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn import_private_key(
        directory: &Path,
        name: &str,
        source: &str,
        password: &str,
    ) -> Result<PathBuf, String> {
        SshKeyImport {
            private: Zeroizing::new(source.to_string()),
            ..Default::default()
        }
        .save(directory, name, password)
    }
    #[test]
    fn key_preview_reads_metadata_without_a_password_or_writing_a_companion() {
        let dir = tempfile::tempdir().unwrap();
        for (name, pass) in [("plain", ""), ("protected", "example passphrase")] {
            let path = generate_key(dir.path(), name, pass).unwrap();
            let public = read_public_key(&path).unwrap();
            let expected = PublicKey::from_openssh(&public)
                .unwrap()
                .fingerprint(ssh_key::HashAlg::Sha256)
                .to_string();
            assert_eq!(key_requires_passphrase(&path).unwrap(), !pass.is_empty());
            let details = SshKeyImport::from_file(&path).unwrap().details().unwrap();
            assert_eq!(details.algorithm, "Ed25519");
            assert_eq!(details.public, public);
            assert_eq!(details.fingerprint.as_deref(), Some(expected.as_str()));
            assert_eq!(details.encrypted, !pass.is_empty());
            fs::remove_file(public_companion(&path)).unwrap();
            let derived = SshKeyImport::from_file(&path).unwrap().details().unwrap();
            assert_eq!(derived.fingerprint, details.fingerprint);
            assert!(!public_companion(&path).exists());
        }
        let path = dir.path().join("plain");
        fs::write(
            public_companion(&path),
            read_public_key(&dir.path().join("protected")).unwrap(),
        )
        .unwrap();
        assert!(SshKeyImport::from_file(&path).unwrap().details().is_err());
    }

    #[test]
    fn empty_passphrase_creates_a_private_openssh_key_without_encryption() {
        let dir = tempfile::tempdir().unwrap();
        let path = generate_key(dir.path(), "id_Ran", "").unwrap();
        let private = PrivateKey::from_openssh(fs::read(&path).unwrap()).unwrap();
        assert!(!private.is_encrypted());
        assert_eq!(
            private.public_key().to_openssh().unwrap(),
            read_public_key(&path).unwrap()
        );
        assert!(generate_key(dir.path(), "id_Ran", "").is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
            // Exercise the same parser the built-in transport uses.
            let parsed =
                rift_ssh::public_key_from_identity(fs::read_to_string(&path).unwrap().as_str())
                    .unwrap();
            assert_eq!(parsed, read_public_key(&path).unwrap());
        }
    }

    #[test]
    fn pasted_ssh_bundle_requires_one_matching_user_identity_and_saves_all_or_nothing() {
        use ssh_key::certificate::{Builder, CertType};
        let dir = tempfile::tempdir().unwrap();
        let private = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).unwrap();
        let ca = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519).unwrap();
        let cert = |key: &PrivateKey, kind: CertType, expires: u64| {
            let mut builder = Builder::new_with_random_nonce(
                &mut UnwrapErr(SysRng),
                key.public_key().key_data().clone(),
                0,
                expires,
            )
            .unwrap();
            builder
                .cert_type(kind)
                .unwrap()
                .valid_principal("developer")
                .unwrap();
            builder.sign(&ca).unwrap().to_openssh().unwrap()
        };
        let public = private.public_key().to_openssh().unwrap() + " work";
        let valid = cert(&private, CertType::User, u64::MAX);
        let make = |public: &str, certificate: &str| SshKeyImport {
            private: private.to_openssh(LineEnding::LF).unwrap(),
            public: public.into(),
            certificate: certificate.into(),
            ..Default::default()
        };
        for (pk, certificate) in [
            (ca.public_key().to_openssh().unwrap(), valid.clone()),
            (public.clone(), cert(&ca, CertType::User, u64::MAX)),
            (public.clone(), cert(&private, CertType::Host, u64::MAX)),
            (public.clone(), cert(&private, CertType::User, 1)),
            (public.clone(), public.clone()),
            (format!("{public}\n{public}"), valid.clone()),
        ] {
            assert!(make(&pk, &certificate).save(dir.path(), "id", "").is_err());
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        }
        let path = make(&public, &valid).save(dir.path(), "id", "").unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        let loaded = SshKeyImport::from_file(&path).unwrap();
        assert_eq!(loaded.public, public);
        assert_eq!(loaded.certificate, valid);
        let unused = dir.path().join("unused");
        assert_eq!(loaded.clone().save(&unused, "id", "").unwrap(), path);
        assert!(!unused.exists());
        fs::write(public_companion(&path), "ssh-ed25519 invalid").unwrap();
        assert!(loaded.save(&unused, "id", "").is_err());
        assert!(!unused.exists());
        fs::write(
            rift_ssh::certificate_companion(&dir.path().join("taken")),
            "existing",
        )
        .unwrap();
        assert!(make(&public, &valid).save(dir.path(), "taken", "").is_err());
        assert!(!dir.path().join("taken").exists());
        assert!(!dir.path().join("taken.pub").exists());
    }

    #[test]
    fn only_private_material_is_required_and_copying_does_not_change_external_files() {
        let tmp = tempfile::tempdir().unwrap();
        let original = generate_key(tmp.path(), "one", "").unwrap();
        let pubpath = public_companion(&original);
        let expected = read_public_key(&original).unwrap();
        fs::remove_file(&pubpath).unwrap();
        let public = read_public_key(&original).unwrap();
        assert_eq!(
            public.split_whitespace().nth(1),
            expected.split_whitespace().nth(1)
        );
        let mut form = SshKeyImport::from_file(&original).unwrap();
        assert_eq!(form.public, public);
        assert!(!pubpath.exists());
        form.detach();
        form.public.clear();
        let path = form.clone().save(tmp.path(), "", "").unwrap();
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("id_")
        );
        assert!(form.save(tmp.path(), "", "").is_err());
        assert!(read_public_key(&path).unwrap().starts_with(&public));
    }

    #[test]
    fn encrypted_import_requires_original_passphrase_and_preserves_protection() {
        let tmp = tempfile::tempdir().unwrap();
        let pw = "test-only passphrase";
        let sample = generate_key(tmp.path(), "source", pw).unwrap();
        let raw = fs::read_to_string(&sample).unwrap();
        let dir = tmp.path().join("import");
        for password in ["", "incorrect"] {
            let error = import_private_key(&dir, "id", &raw, password).unwrap_err();
            assert!(error.contains("口令") && !error.contains("incorrect"));
            assert!(!dir.join("id").exists() && !dir.join("id.pub").exists());
        }
        let key = import_private_key(&dir, "id", &raw.replace('\n', "\r\n"), pw).unwrap();
        let saved = fs::read_to_string(&key).unwrap();
        assert!(raw == saved);
        assert!(PrivateKey::from_openssh(saved).unwrap().is_encrypted());
        let public = read_public_key(&key).unwrap();
        assert!(public.ends_with(" id"));
        assert_eq!(
            public.split_whitespace().nth(1),
            read_public_key(&sample).unwrap().split_whitespace().nth(1)
        );
        assert!(import_private_key(&dir, "id", &raw, pw).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o077, 0);
            assert_eq!(key.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
    }

    #[test]
    fn pasted_text_accepts_exactly_one_complete_private_key() {
        let tmp = tempfile::tempdir().unwrap();
        let source = generate_key(tmp.path(), "source", "").unwrap();
        let raw = fs::read_to_string(&source).unwrap();
        let public = read_public_key(&source).unwrap();
        let dir = tmp.path().join("import");
        for invalid in [
            "",
            &public,
            &format!("{raw}{raw}"),
            &format!("{raw}unexpected"),
            &raw.replace("END OPENSSH", "END RSA"),
            &raw[..raw.len() / 2],
            &"x".repeat(1024 * 1024 + 1),
        ] {
            assert!(import_private_key(&dir, "id", invalid, "").is_err());
        }
        assert!(import_private_key(&dir, "../id", &raw, "").is_err());
        assert!(import_private_key(&dir, "id", &raw, "new password").is_err());
        assert!(!dir.join("id").exists() && !dir.join("id.pub").exists());
        let path = import_private_key(&dir, "id", &format!("\u{feff}{raw}   "), "").unwrap();
        assert!(fs::read_to_string(path).unwrap() == raw);
    }

    #[test]
    fn temporary_ssh_key_is_encrypted_and_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let pw = "disposable-key-passphrase";
        assert!(generate_key(dir.path(), "../outside", pw).is_err());
        assert!(generate_key(dir.path(), "sample", "x\ny").is_err());
        let key = generate_key(dir.path(), "test key", pw).unwrap();
        let before = fs::read_to_string(&key).unwrap();
        assert!(!before.contains(pw));
        let decoded = PrivateKey::from_openssh(&before).unwrap();
        assert!(decoded.is_encrypted());
        let unlocked = decoded.decrypt(pw).unwrap();
        assert_eq!(
            read_public_key(&key).unwrap(),
            unlocked.public_key().to_openssh().unwrap()
        );
        assert!(generate_key(dir.path(), "test key", pw).is_err());
        assert_eq!(before, fs::read_to_string(&key).unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(key.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        fs::copy(&key, public_companion(&key)).unwrap();
        assert!(read_public_key(&key).is_err());
    }
}

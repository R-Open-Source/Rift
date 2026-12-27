//! Key generation is local and uses the OpenSSH file format. The passphrase
//! never travels through command-line arguments or the environment.
use ssh_key::{
    Algorithm, LineEnding, PrivateKey, PublicKey, getrandom::SysRng, rand_core::UnwrapErr,
};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub fn public_companion(key: &Path) -> PathBuf {
    let mut path = key.as_os_str().to_owned();
    path.push(".pub");
    path.into()
}

pub fn read_public_key(key: &Path) -> Result<String, String> {
    let path = public_companion(key);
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
    let exists = "同名密钥已存在，请更换名称";
    if path.symlink_metadata().is_ok() || public.symlink_metadata().is_ok() {
        return Err(exists.into());
    }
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
    let stage = |bytes: &[u8]| -> Result<tempfile::NamedTempFile, String> {
        let mut file = tempfile::NamedTempFile::new_in(directory).map_err(|_| failure)?;
        file.write_all(bytes).map_err(|_| failure)?;
        file.as_file().sync_all().map_err(|_| failure)?;
        Ok(file)
    };
    let private_file = stage(private.as_bytes())?;
    let public_file = stage(public_bytes.as_bytes())?;
    let public_handle = public_file
        .persist_noclobber(&public)
        .map_err(|_| failure)?;
    if private_file.persist_noclobber(&path).is_err() {
        if let Ok(ours) = same_file::Handle::from_file(public_handle)
            && same_file::Handle::from_path(&public).is_ok_and(|current| current == ours)
        {
            let _ = fs::remove_file(&public);
        }
        return Err(failure.into());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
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
            let out = std::process::Command::new("ssh-keygen")
                .args(["-y", "-P", "", "-f"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(out.status.success());
            assert_eq!(
                String::from_utf8(out.stdout)
                    .unwrap()
                    .split_whitespace()
                    .nth(1),
                read_public_key(&path).unwrap().split_whitespace().nth(1)
            );
        }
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

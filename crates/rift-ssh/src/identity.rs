//! OpenSSH user certificates accompany an explicit private key, not a
//! server's host key. The server still decides which CAs and users to trust.
use super::{Error, Result};
use russh::keys::{Certificate, PublicKey, ssh_key::certificate::CertType};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncReadExt;

pub fn certificate_companion(key: &Path) -> PathBuf {
    let mut path = key.as_os_str().to_owned();
    path.push("-cert.pub");
    path.into()
}

/// Reject malformed, mismatched and expired certificates before any attempt
/// to authenticate. Verifying the embedded signature checks integrity only.
pub fn check_user_certificate(
    text: &str,
    public: &PublicKey,
) -> std::result::Result<Certificate, &'static str> {
    let text = text.trim();
    if text.len() > 65536 || text.contains(['\n', '\r', '\0']) {
        return Err("请填写一行完整的 OpenSSH 用户证书");
    }
    let cert =
        Certificate::from_openssh(text).map_err(|_| "无法识别证书，请使用 OpenSSH 用户证书")?;
    if cert.cert_type() != CertType::User {
        return Err("主机证书不能用于用户登录");
    }
    if cert.public_key() != public.key_data() {
        return Err("证书与私钥不匹配");
    }
    cert.verify_signature()
        .map_err(|_| "用户证书签名无效或不受支持")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "请检查本机时间")?
        .as_secs();
    if now < cert.valid_after() {
        return Err("用户证书尚未生效");
    }
    if now >= cert.valid_before() {
        return Err("用户证书已过期");
    }
    Ok(cert)
}

pub(super) async fn load_certificate(
    path: &Path,
    public: &PublicKey,
) -> Result<Option<Certificate>> {
    let path = certificate_companion(path);
    let meta = match tokio::fs::metadata(&path).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        result => result.map_err(|_| Error::Invalid("无法读取配套用户证书".into()))?,
    };
    if !meta.is_file() || meta.len() > 65536 {
        return Err(Error::Invalid("用户证书文件无效".into()));
    }
    let mut raw = String::new();
    tokio::fs::File::open(path)
        .await?
        .take(65537)
        .read_to_string(&mut raw)
        .await?;
    check_user_certificate(&raw, public)
        .map(Some)
        .map_err(|message| Error::Invalid(message.into()))
}

#[cfg(test)]
mod tests {
    use russh::keys::{
        self,
        ssh_key::{getrandom::SysRng, rand_core::UnwrapErr},
    };

    #[test]
    fn pkcs8_pem_and_encrypted_pem_use_the_same_login_codec() {
        let key =
            keys::PrivateKey::random(&mut UnwrapErr(SysRng), keys::Algorithm::Ed25519).unwrap();
        let expected = key.public_key().to_openssh().unwrap();
        let mut plain = Vec::new();
        keys::encode_pkcs8_pem(&key, &mut plain).unwrap();
        let plain = String::from_utf8(plain).unwrap();
        assert_eq!(crate::import_public_key(&plain, "").unwrap(), expected);
        let mut encrypted = Vec::new();
        keys::encode_pkcs8_pem_encrypted(&key, b"test-only", 1000, &mut encrypted).unwrap();
        let encrypted = String::from_utf8(encrypted).unwrap();
        assert!(matches!(
            crate::auth::unprotected_key(&encrypted),
            Err(keys::Error::KeyIsEncrypted)
        ));
        assert!(crate::import_public_key(&encrypted, "invalid").is_err());
        assert_eq!(
            crate::import_public_key(&encrypted, "test-only").unwrap(),
            expected
        );
    }
}

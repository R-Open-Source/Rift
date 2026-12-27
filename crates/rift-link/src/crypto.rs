use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Serialize, de::DeserializeOwned};
use zeroize::Zeroizing;

pub(crate) fn random_key() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("无法生成设备密钥"))?;
    Ok(bytes)
}

fn cipher(key: &[u8; 32]) -> Result<aead::LessSafeKey> {
    let key =
        aead::UnboundKey::new(&aead::AES_256_GCM, key).map_err(|_| anyhow!("云端密钥无效"))?;
    Ok(aead::LessSafeKey::new(key))
}

pub(crate) fn seal(key: &[u8; 32], context: &str, value: &impl Serialize) -> Result<String> {
    let mut bytes = Zeroizing::new(serde_json::to_vec(value)?);
    let mut nonce = [0; aead::NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow!("无法生成随机数"))?;
    cipher(key)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(context.as_bytes()),
            &mut *bytes,
        )
        .map_err(|_| anyhow!("加密失败"))?;
    let mut envelope = Vec::with_capacity(bytes.len() + nonce.len());
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&bytes);
    Ok(B64.encode(envelope))
}

pub(crate) fn open<T: DeserializeOwned>(
    key: &[u8; 32],
    context: &str,
    envelope: &str,
) -> Result<T> {
    let mut bytes = Zeroizing::new(
        B64.decode(envelope)
            .map_err(|_| anyhow!("无法解析加密数据"))?,
    );
    ensure!(
        bytes.len() >= aead::NONCE_LEN + aead::AES_256_GCM.tag_len(),
        "加密数据不完整"
    );
    let (nonce, data) = bytes.split_at_mut(aead::NONCE_LEN);
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| anyhow!("随机数无效"))?;
    let plain = cipher(key)?
        .open_in_place(nonce, aead::Aad::from(context.as_bytes()), data)
        .map_err(|_| anyhow!("解密校验未通过，请检查配对信息"))?;
    serde_json::from_slice(plain).map_err(|_| anyhow!("设备数据格式不兼容"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealed_data_is_bound_to_its_purpose_and_revision() {
        let key = random_key().unwrap();
        let data = seal(&key, "profiles/1", &"example.test").unwrap();
        assert!(!data.contains("example.test"));
        assert_eq!(
            open::<String>(&key, "profiles/1", &data).unwrap(),
            "example.test"
        );
        assert!(open::<String>(&key, "profiles/2", &data).is_err());
        assert!(open::<String>(&random_key().unwrap(), "profiles/1", &data).is_err());
        let mut bad = B64.decode(data).unwrap();
        bad[16] ^= 1;
        assert!(open::<String>(&key, "profiles/1", &B64.encode(bad)).is_err());
    }
}

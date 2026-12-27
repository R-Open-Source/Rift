use anyhow::{Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use iroh::{EndpointAddr, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

const PREFIX: &str = "rift1.";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerAddress {
    pub url: String,
    pub id: EndpointId,
    pub discovery_port: Option<u16>,
}
impl ServerAddress {
    pub(crate) fn loopback(&self) -> bool {
        url::Url::parse(&self.url).is_ok_and(|url| {
            url.host_str() == Some("localhost")
                || matches!(url.host(),Some(url::Host::Ipv4(addr)) if addr.is_loopback())
                || matches!(url.host(),Some(url::Host::Ipv6(addr)) if addr.is_loopback())
        })
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(self.url.len() <= 512, "服务地址过长");
        let url = url::Url::parse(&self.url).map_err(|_| anyhow!("请输入 RiftServer 地址"))?;
        ensure!(
            matches!(url.scheme(), "https" | "http")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
                && url.query().is_none()
                && url.path() == "/"
                && url.port() != Some(0)
                && self.discovery_port != Some(0),
            "服务地址只允许 HTTP(S) 主机和端口"
        );
        ensure!(
            url.scheme() == "https" || self.loopback(),
            "除本机回环测试外，RiftServer 地址必须使用 HTTPS"
        );
        Ok(())
    }
    pub fn peer(&self, id: EndpointId) -> Result<EndpointAddr> {
        Ok(EndpointAddr::new(id).with_relay_url(self.url.parse()?))
    }
}

/// A bearer invitation is never an enrolled device's long-term identity.
/// Only the temporary public key and a sealed, short-lived capsule reach RiftServer.
/// The invitation contains no long-term sync key. New devices generate their
/// own unrelated identity. Never format this as Debug or put it in a URL.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invite {
    pub server: ServerAddress,
    secret: [u8; 32],
    wrap: Option<[u8; 32]>,
}
impl Drop for Invite {
    fn drop(&mut self) {
        self.secret.zeroize();
        self.wrap.zeroize();
    }
}
impl Invite {
    pub fn bootstrap(server: ServerAddress) -> Self {
        Self {
            server,
            secret: SecretKey::generate().to_bytes(),
            wrap: None,
        }
    }
    pub fn parse(code: &str) -> Result<Self> {
        let invalid = || anyhow!("配对码无效，请从 Rift 或 RiftServer 重新复制");
        ensure!(code.len() < 4096, "配对码过长");
        let bytes = Zeroizing::new(
            B64.decode(code.trim().strip_prefix(PREFIX).ok_or_else(invalid)?)
                .map_err(|_| invalid())?,
        );
        let invite: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        invite.server.validate()?;
        Ok(invite)
    }
    pub fn encode(&self) -> Result<Zeroizing<String>> {
        self.server.validate()?;
        let bytes = Zeroizing::new(serde_json::to_vec(self)?);
        let mut result = Zeroizing::new(String::from(PREFIX));
        B64.encode_string(&*bytes, &mut result);
        Ok(result)
    }
    pub fn id(&self) -> EndpointId {
        self.key().public()
    }
    pub(crate) fn key(&self) -> SecretKey {
        SecretKey::from_bytes(&self.secret)
    }
    fn context(&self) -> String {
        format!("rift/1/{}/invite/{}", self.server.id, self.id())
    }
    pub(crate) fn device(&self, name: &str, capsule: Option<String>) -> Result<DeviceKey> {
        let name = name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 48 && !name.chars().any(char::is_control),
            "设备名称需要 1 到 48 个字符"
        );
        Ok(DeviceKey {
            server: self.server.clone(),
            name: name.into(),
            secret: SecretKey::generate().to_bytes(),
            group: match (self.wrap.as_ref(), capsule) {
                (Some(wrap), Some(blob)) => crate::crypto::open(wrap, &self.context(), &blob)?,
                (None, None) => crate::crypto::random_key()?,
                _ => return Err(anyhow!("配对码不匹配")),
            },
            owner: self.wrap.is_none(),
        })
    }
}

/// Stored in the OS vault. It must never be part of a settings export.
#[derive(Clone, Serialize, Deserialize)]
pub struct DeviceKey {
    pub server: ServerAddress,
    pub name: String,
    pub owner: bool,
    secret: [u8; 32],
    pub(crate) group: [u8; 32],
}
impl Drop for DeviceKey {
    fn drop(&mut self) {
        self.secret.zeroize();
        self.group.zeroize();
    }
}
impl DeviceKey {
    pub fn id(&self) -> EndpointId {
        self.key().public()
    }
    pub(crate) fn key(&self) -> SecretKey {
        SecretKey::from_bytes(&self.secret)
    }
    pub(crate) fn invitation(&self) -> Result<(Invite, String)> {
        let wrap = Zeroizing::new(crate::crypto::random_key()?);
        let invite = Invite {
            server: self.server.clone(),
            secret: SecretKey::generate().to_bytes(),
            wrap: Some(*wrap),
        };
        let capsule = crate::crypto::seal(&wrap, &invite.context(), &self.group)?;
        Ok((invite, capsule))
    }
    pub fn store(&self) -> Result<Zeroizing<String>> {
        Ok(Zeroizing::new(serde_json::to_string(self)?))
    }
    pub fn load(input: &str) -> Result<Self> {
        let device: Self = serde_json::from_str(input).map_err(|_| anyhow!("无法读取设备密钥"))?;
        device.server.validate()?;
        Ok(device)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invite_and_server_each_have_only_one_part_of_the_pairing_secret() {
        let address = ServerAddress {
            url: "https://rift.example.org".into(),
            id: SecretKey::generate().public(),
            discovery_port: Some(8787),
        };
        let owner = Invite::bootstrap(address).device("owner", None).unwrap();
        let (invite, capsule) = owner.invitation().unwrap();
        let (other, _) = owner.invitation().unwrap();
        assert!(invite.wrap != Some(owner.group));
        let code = invite.encode().unwrap();
        assert!(
            Invite::parse(&code)
                .unwrap()
                .device("receiver", None)
                .is_err()
        );
        assert!(other.device("receiver", Some(capsule.clone())).is_err());
        let device = invite.device("receiver", Some(capsule)).unwrap();
        assert!(device.group == owner.group && device.id() != owner.id() && !device.owner);
        assert!(Invite::parse("https://example.org?not-a-ticket").is_err());
    }
    #[test]
    fn no_plaintext_or_embedded_credentials_in_external_relay_urls() {
        for invalid in [
            "http://remote.test",
            "http://192.168.1.1",
            "https://user:pwd@remote.test",
            "https://remote.test/api",
            "https://remote.test/?auth=yes",
        ] {
            let address = ServerAddress {
                url: invalid.into(),
                id: SecretKey::generate().public(),
                discovery_port: None,
            };
            assert!(address.validate().is_err());
        }
    }
}

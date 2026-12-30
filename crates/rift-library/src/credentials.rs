//! Only the encrypted library carries this data. No Debug implementation,
//! keychain addresses or local filenames cross the device boundary.
use super::*;
use rift_core::{LoginIdentity, ProtocolKind};
use ring::hmac;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    pub username: String,
    pub password: String,
    pub token: String,
}

impl Secret {
    fn validate(&self, protocol: ProtocolKind) -> Result<()> {
        ensure!(
            !self.password.is_empty()
                && [&self.username, &self.password, &self.token]
                    .iter()
                    .all(|s| s.len() <= 64 * 1024 && !s.contains(['\0', '\r', '\n'])),
            "保存的登录凭据格式无效"
        );
        if protocol == ProtocolKind::S3 {
            ensure!(!self.username.is_empty(), "缺少访问密钥 ID");
        } else {
            ensure!(self.token.is_empty(), "登录凭据类型不匹配");
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedLogin {
    pub name: String,
    pub username: String,
    pub protocol: ProtocolKind,
    pub secret: Option<Secret>,
}

impl SharedLogin {
    pub fn identity(&self, id: &str) -> LoginIdentity {
        LoginIdentity {
            name: self.name.clone(),
            username: self.username.clone(),
            protocol: self.protocol,
            id: id.to_owned(),
            key_path: None,
            has_password: self.secret.is_some(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct KeyMaterial {
    pub private: String,
    pub public: String,
    pub certificate: String,
}

impl KeyMaterial {
    fn id(&self) -> Result<String> {
        let data = Zeroizing::new(serde_json::to_vec(self)?);
        Ok(digest(&*data))
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct KeyBinding {
    pub id: String,
    pub passphrase: String,
}

/// A shared key is included once even when used by hundreds of hosts.
/// Bindings (including their optional passphrase) belong to individual
/// profiles or named logins. These namespaces must never alias one another.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub logins: BTreeMap<String, Secret>,
    pub identities: BTreeMap<String, SharedLogin>,
    pub profile_keys: BTreeMap<String, KeyBinding>,
    pub identity_keys: BTreeMap<String, KeyBinding>,
    pub keys: BTreeMap<String, KeyMaterial>,
}

impl Credentials {
    pub fn is_empty(&self) -> bool {
        self.logins.is_empty() && self.identities.is_empty() && !self.has_keys()
    }
    fn has_keys(&self) -> bool {
        !self.profile_keys.is_empty() || !self.identity_keys.is_empty() || !self.keys.is_empty()
    }
    pub fn register(&mut self, file: KeyMaterial) -> Result<String> {
        let id = file.id()?;
        self.keys.entry(id.clone()).or_insert(file);
        Ok(id)
    }
    pub fn omit_keys(&mut self) {
        self.profile_keys.clear();
        self.identity_keys.clear();
        self.keys.clear();
    }
    pub(super) fn validate(&self, profiles: &BTreeMap<String, ConnectionProfile>) -> Result<()> {
        ensure!(self.identities.len() <= 2048, "通用凭据数量超出上限");
        for (id, secret) in &self.logins {
            let p = profiles
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("找不到凭据对应的连接"))?;
            secret.validate(p.kind())?;
        }
        for (id, item) in &self.identities {
            ensure!(
                !id.chars().any(char::is_control) && !item.name.chars().any(char::is_control),
                "通用凭据格式无效"
            );
            item.identity(id)
                .validate()
                .map_err(|_| anyhow::anyhow!("通用凭据格式无效"))?;
            if let Some(s) = &item.secret {
                s.validate(item.protocol)?;
            }
        }
        for id in self.profile_keys.keys() {
            ensure!(
                profiles.get(id).is_some_and(|p| matches!(
                    p.kind(),
                    ProtocolKind::Ssh | ProtocolKind::Sftp
                ) && !(p.kind() == ProtocolKind::Sftp
                    && self.logins.contains_key(id))),
                "私钥与连接不匹配"
            );
        }
        for id in self.identity_keys.keys() {
            ensure!(
                self.identities
                    .get(id)
                    .is_some_and(|i| i.protocol == ProtocolKind::Ssh),
                "私钥与通用凭据不匹配"
            );
        }
        let mut used = BTreeSet::new();
        for binding in self
            .profile_keys
            .values()
            .chain(self.identity_keys.values())
        {
            ensure!(
                self.keys.contains_key(&binding.id)
                    && binding.passphrase.len() <= 65536
                    && !binding.passphrase.contains(['\0', '\n', '\r']),
                "SSH 密钥引用无效"
            );
            used.insert(&binding.id);
        }
        ensure!(self.keys.len() == used.len(), "存在未绑定的私钥");
        for (id, k) in &self.keys {
            ensure!(
                k.id()? == *id
                    && k.private.len() <= 1024 * 1024
                    && k.private.starts_with("-----BEGIN ")
                    && k.private.contains("PRIVATE KEY-----")
                    && k.public.len() <= 65536
                    && k.certificate.len() <= 65536
                    && !k.public.contains(['\0', '\n', '\r'])
                    && !k.certificate.contains(['\0', '\n', '\r']),
                "SSH 密钥格式无效"
            );
        }
        Ok(())
    }
    pub(super) fn has_profile(&self, id: &str) -> bool {
        self.logins.contains_key(id) || self.profile_keys.contains_key(id)
    }
    pub(super) fn take_files(&mut self, a: &Self, b: &Self) -> Result<()> {
        for binding in self
            .profile_keys
            .values()
            .chain(self.identity_keys.values())
        {
            let key = a
                .keys
                .get(&binding.id)
                .or_else(|| b.keys.get(&binding.id))
                .ok_or_else(|| anyhow::anyhow!("找不到绑定的密钥"))?;
            self.keys
                .entry(binding.id.clone())
                .or_insert_with(|| key.clone());
        }
        Ok(())
    }
}

/// Credential equality markers belong to one paired device. Hashing a
/// password directly would turn connections.toml into an offline verifier.
pub(super) struct Tags(hmac::Key);

impl Tags {
    pub(super) fn new(group: &[u8; 32], device: &str) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, group);
        let subkey = hmac::sign(
            &key,
            format!("rift/credentials/index/v1/{device}").as_bytes(),
        );
        Self(hmac::Key::new(hmac::HMAC_SHA256, subkey.as_ref()))
    }
    pub(super) fn sign(&self, value: &impl Serialize) -> Result<String> {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let bytes = Zeroizing::new(serde_json::to_vec(value)?);
        Ok(URL_SAFE_NO_PAD.encode(hmac::sign(&self.0, &bytes).as_ref()))
    }
}
pub(super) struct Merge<'a> {
    pub base: &'a SyncIndex,
    pub tags: &'a Tags,
    pub prefer: Option<Prefer>,
    pub review: &'a mut Review,
    pub include_keys: bool,
    pub active: bool,
    pub markers: BTreeMap<String, String>,
    pub changed: usize,
}

impl Merge<'_> {
    // Keys and login passwords have independent histories. A skipped key is
    // unknown, never a local deletion. Even an explicit "prefer local"
    // decision about a password must preserve that cloud key.
    fn choose<T: Serialize + Clone + PartialEq>(
        &mut self,
        kind: &str,
        id: &str,
        label: &str,
        local: Option<&T>,
        cloud: Option<&T>,
        enabled: bool,
    ) -> Result<Option<T>> {
        if !self.active || !enabled {
            return Ok(cloud.cloned());
        }
        let slot = self.tags.sign(&(kind, id))?;
        let previous = self.base.credential_tags.get(&slot);
        let tag = |item: &T| self.tags.sign(&(kind, id, item));
        let a = local.map(tag).transpose()?;
        let b = cloud.map(tag).transpose()?;
        let selected = if a == b {
            local
        } else if previous.is_some() && (a.is_none() || b.is_none()) {
            self.review.conflict(label, true);
            if self.prefer == Some(Prefer::Cloud) {
                cloud
            } else {
                local
            }
        } else if a.as_ref() == previous {
            cloud
        } else if b.as_ref() == previous {
            local
        } else {
            self.review.conflict(label, false);
            if self.prefer == Some(Prefer::Cloud) {
                cloud
            } else {
                local
            }
        };
        if let Some(item) = selected {
            self.markers.insert(slot, tag(item)?);
        }
        self.changed += usize::from(selected != local);
        Ok(selected.cloned())
    }
    pub(super) fn merge_credentials(
        &mut self,
        local: &Library,
        cloud: &Library,
        merged: &mut Library,
    ) -> Result<()> {
        let a = &local.credentials;
        let b = &cloud.credentials;
        let out = &mut merged.credentials;
        for (id, profile) in &merged.profiles {
            let from_local = local
                .profiles
                .get(id)
                .is_some_and(|item| same_destination(item, profile));
            let from_cloud = cloud
                .profiles
                .get(id)
                .is_some_and(|item| same_destination(item, profile));
            // If an endpoint changed, use only the matching half. Never carry
            // material from the previous destination, even on a conflict.
            let local_login = a.logins.get(id).filter(|_| from_local);
            let cloud_login = b.logins.get(id).filter(|_| from_cloud);
            let local_key = a.profile_keys.get(id).filter(|_| from_local);
            let cloud_key = b.profile_keys.get(id).filter(|_| from_cloud);
            let scope = destination_id(profile)?;
            if let Some(login) = self.choose(
                "login",
                &scope,
                &format!("{} · 登录凭据", profile.name),
                local_login,
                cloud_login,
                true,
            )? {
                out.logins.insert(id.clone(), login);
            }
            if let Some(key) = self.choose(
                "key",
                &scope,
                &format!("{} · SSH 私钥", profile.name),
                local_key,
                cloud_key,
                self.include_keys,
            )? {
                out.profile_keys.insert(id.clone(), key);
            }
        }
        let ids: BTreeSet<_> = a.identities.keys().chain(b.identities.keys()).collect();
        for id in ids {
            let left = a.identities.get(id);
            let right = b.identities.get(id);
            let name = &left.or(right).expect("union contains the ID").name;
            let Some(item) = self.choose(
                "identity",
                id,
                &format!("{name} · 通用凭据"),
                left,
                right,
                true,
            )?
            else {
                continue;
            };
            let matches = |other: &SharedLogin| {
                other.username == item.username && other.protocol == item.protocol
            };
            let scope = digest(serde_json::to_vec(&(id, item.protocol, &item.username))?);
            if let Some(key) = self.choose(
                "identity-key",
                &scope,
                &format!("{name} · SSH 私钥"),
                a.identity_keys
                    .get(id)
                    .filter(|_| left.is_some_and(matches)),
                b.identity_keys
                    .get(id)
                    .filter(|_| right.is_some_and(matches)),
                self.include_keys,
            )? {
                out.identity_keys.insert(id.clone(), key);
            }
            out.identities.insert(id.clone(), item);
        }
        out.take_files(a, b)?;
        Ok(())
    }
}

// Match the desktop credential vault's destination fields. Exclude the
// device-specific private key path, display name, tags and local folders.
fn destination_id(p: &ConnectionProfile) -> Result<String> {
    let endpoint = match &p.config {
        ConnectionConfig::Ssh(c) => serde_json::json!([
            "ssh",
            c.host,
            c.port,
            c.username,
            c.jump_host,
            c.jump_profile_id
        ]),
        ConnectionConfig::Sftp(c) => serde_json::json!(["sftp", c.host, c.port, c.username]),
        ConnectionConfig::Smb(c) => {
            serde_json::json!(["smb", c.host, c.port, c.username, c.share, c.domain])
        }
        ConnectionConfig::S3(c) => serde_json::json!([
            "s3",
            c.endpoint,
            c.bucket,
            c.use_tls,
            c.region,
            c.force_path_style
        ]),
        ConnectionConfig::LocalTerminal(_) => bail!("本地终端不能绑定同步凭据"),
    };
    Ok(digest(serde_json::to_vec(&(&p.id, endpoint))?))
}
pub(super) fn same_destination(a: &ConnectionProfile, b: &ConnectionProfile) -> bool {
    matches!((destination_id(a),destination_id(b)),(Ok(a),Ok(b)) if a==b)
}

//! Pin the server identity before requesting any user secret. Read existing
//! OpenSSH records without executing ssh(1), commands or configuration snippets.
use super::{Challenge, Error, Interaction, Login, Result, forward};
use hmac::{Hmac, KeyInit, Mac};
use russh::{
    client,
    keys::{
        HashAlg, PublicKey, PublicKeyOrCertificate,
        ssh_key::known_hosts::{Entry, HostPatterns, Marker},
    },
};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::{Arc, OnceLock},
};

#[derive(Clone)]
pub struct KnownHosts {
    path: PathBuf,
    extra: Vec<PathBuf>,
}

pub(super) fn normalized(host: &str) -> Result<String> {
    let value = host.trim();
    let name = value
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(value);
    if let Ok(ip) = name.parse::<std::net::IpAddr>() {
        return Ok(ip.to_string());
    }
    if name.is_empty()
        || name.starts_with('-')
        || name.len() > 253
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || "._-".contains(c))
    {
        return Err(Error::Invalid("主机名或 IP 地址无效".into()));
    }
    Ok(name.to_ascii_lowercase())
}

fn authority(host: &str, port: u16) -> String {
    if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    }
}

fn matches_name(patterns: &HostPatterns, name: &str) -> bool {
    match patterns {
        HostPatterns::HashedName { salt, hash } => {
            // OpenSSH |1| hostnames use HMAC-SHA1; this does not select an SSH signature algorithm.
            Hmac::<sha1::Sha1>::new_from_slice(salt)
                .is_ok_and(|h| h.chain_update(name.as_bytes()).verify_slice(hash).is_ok())
        }
        HostPatterns::Patterns(patterns) => {
            let mut found = false;
            for pattern in patterns {
                let p = pattern.strip_prefix('!').unwrap_or(pattern);
                let is_match = if p.contains(['*', '?']) {
                    let escaped = p
                        .chars()
                        .map(|c| match c {
                            '[' => "[[]".into(),
                            ']' => "[]]".into(),
                            _ => c.to_ascii_lowercase().to_string(),
                        })
                        .collect::<String>();
                    glob::Pattern::new(&escaped).is_ok_and(|p| p.matches(name))
                } else {
                    p.eq_ignore_ascii_case(name)
                };
                if is_match {
                    if p != pattern {
                        return false;
                    }
                    found = true;
                }
            }
            found
        }
    }
}

impl KnownHosts {
    /// A private store, including for the mobile sandbox and isolated tests.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            extra: Vec::new(),
        }
    }
    pub fn desktop() -> Result<Self> {
        let base = directories::BaseDirs::new()
            .ok_or_else(|| Error::Invalid("无法确定配置目录".into()))?;
        let path = rift_core::ProfileStore::default_config_path()
            .and_then(|p| p.parent().map(|dir| dir.join("known_hosts")))
            .ok_or_else(|| Error::Invalid("无法确定主机密钥目录".into()))?;
        let mut extra = vec![base.home_dir().join(".ssh/known_hosts")];
        #[cfg(unix)]
        extra.push("/etc/ssh/ssh_known_hosts".into());
        #[cfg(windows)]
        if let Some(dir) = std::env::var_os("ProgramData") {
            extra.push(PathBuf::from(dir).join("ssh/ssh_known_hosts"));
        }
        Ok(Self { path, extra })
    }
    fn check(&self, address: &str, key: &PublicKey) -> Result<bool> {
        let mut matched = false;
        for path in std::iter::once(&self.path).chain(&self.extra) {
            let content = match fs::read_to_string(path) {
                Ok(c) => c,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let mut existing = false;
            let mut valid = false;
            for line in content
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.starts_with('#'))
            {
                let mut fields = line.split_whitespace();
                let patterns = if line.starts_with('@') {
                    fields.nth(1)
                } else {
                    fields.next()
                };
                if !patterns
                    .and_then(|s| s.parse::<HostPatterns>().ok())
                    .is_some_and(|p| matches_name(&p, address))
                {
                    continue;
                }
                let entry = line
                    .parse::<Entry>()
                    .map_err(|_| Error::Invalid("无法解析已保存的 SSH 主机密钥".into()))?;
                let same = entry.public_key().key_data() == key.key_data();
                match entry.marker() {
                    Some(Marker::Revoked) if same => return Err(Error::Changed),
                    Some(Marker::Revoked) => continue,
                    Some(_) => {
                        existing = true;
                    }
                    None => {
                        existing = true;
                        valid |= same;
                    }
                }
            }
            if existing && !valid {
                return Err(Error::Changed);
            }
            matched |= valid;
        }
        Ok(matched)
    }
    fn store(&self, address: &str, key: &PublicKey) -> Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| Error::Invalid("无法确定主机密钥目录".into()))?;
        fs::create_dir_all(parent)?;
        let mut options = fs::OpenOptions::new();
        options.append(true).read(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let guard = options.open(self.path.with_extension("hosts.lock"))?;
        guard.lock()?;
        // Another tab or process may have pinned this host while the dialog was open.
        if !self.check(address, key)? {
            let public = key.to_openssh().map_err(|_| Error::Key)?;
            let mut file = options.open(&self.path)?;
            writeln!(file, "\n{address} {public}")?;
            file.sync_data()?;
        }
        Ok(())
    }
    async fn verify(&self, address: String, key: PublicKey, ui: &dyn Interaction) -> Result<()> {
        let check = self.clone();
        let query = address.clone();
        let public = key.clone();
        let known = tokio::task::spawn_blocking(move || check.check(&query, &public))
            .await
            .map_err(|_| Error::Closed)??;
        if known {
            return Ok(());
        }
        let challenge = Challenge::HostKey {
            address: address.clone(),
            algorithm: key.algorithm().to_string(),
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
        };
        let response = ui.answer(challenge).await?;
        if response.as_str() == "once" {
            return Ok(());
        }
        if response.as_str() != "yes" {
            return Err(Error::Cancelled);
        }
        let save = self.clone();
        tokio::task::spawn_blocking(move || save.store(&address, &key))
            .await
            .map_err(|_| Error::Closed)?
    }
}

struct Trust {
    address: String,
    records: KnownHosts,
    interaction: Arc<dyn Interaction>,
}
pub(super) struct Client {
    trust: Option<Trust>,
    confirmed: Arc<OnceLock<String>>,
    remote: forward::Remote,
}
impl Client {
    pub(super) fn new(
        login: &Login,
        host: String,
        confirmed: Arc<OnceLock<String>>,
        remote: forward::Remote,
    ) -> Self {
        let trust = Trust {
            address: authority(&host, login.config.port),
            records: login.known_hosts.clone(),
            interaction: login.interaction.clone(),
        };
        Self {
            trust: Some(trust),
            confirmed,
            remote,
        }
    }
}
impl client::Handler for Client {
    type Error = Error;
    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Err(Error::Invalid("需要已验证的普通主机密钥".into()));
        };
        let trust = self.trust.take().ok_or(Error::Changed)?;
        trust
            .records
            .verify(trust.address, key.clone(), trust.interaction.as_ref())
            .await?;
        self.confirmed
            .set(key.to_openssh().map_err(|_| Error::Key)?)
            .map_err(|_| Error::Changed)?;
        Ok(true)
    }
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: super::Channel,
        host: &str,
        port: u32,
        _origin: &str,
        _origin_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<()> {
        forward::incoming(&self.remote, host, port, channel, reply);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::ssh_key::public::Ed25519PublicKey;

    fn key(n: u8) -> PublicKey {
        PublicKey::new(Ed25519PublicKey([n; 32]).into(), "test")
    }
    #[test]
    fn conflicting_host_dialogs_cannot_overwrite_an_accepted_key() {
        let directory = tempfile::tempdir().unwrap();
        let pins = KnownHosts::new(directory.path().join("known_hosts"));
        let label = authority("192.0.2.5", 2222);
        assert!(!pins.check(&label, &key(1)).unwrap());
        pins.store(&label, &key(1)).unwrap();
        assert!(matches!(pins.store(&label, &key(2)), Err(Error::Changed)));
        assert!(pins.check(&label, &key(1)).unwrap());
        assert!(!pins.check("192.0.2.5", &key(2)).unwrap());
        let revoked = key(1).to_openssh().unwrap();
        std::fs::write(
            &pins.path,
            format!("{label} {revoked}\n@revoked {label} {revoked}\n"),
        )
        .unwrap();
        assert!(matches!(pins.check(&label, &key(1)), Err(Error::Changed)));
    }

    #[test]
    fn host_patterns_respect_exclusions_hashes_ports_and_ipv6() {
        let patterns = "*.example,!test.example".parse::<HostPatterns>().unwrap();
        assert!(matches_name(&patterns, "dev.example"));
        assert!(!matches_name(&patterns, "test.example"));
        let label = authority(&normalized("[2001:0db8::1]").unwrap(), 2201);
        assert_eq!(label, "[2001:db8::1]:2201");
        let salt = vec![42; 20];
        let hash = Hmac::<sha1::Sha1>::new_from_slice(&salt)
            .unwrap()
            .chain_update(label.as_bytes())
            .finalize()
            .into_bytes()
            .into();
        let hashed = HostPatterns::HashedName { salt, hash };
        assert!(matches_name(&hashed, &label));
        assert!(!matches_name(&hashed, "2001:db8::1"));
        for invalid in ["host,other", "*", "@revoked", "host\nother", "-oBadOption"] {
            assert!(normalized(invalid).is_err());
        }
    }
}

//! Only direct SSH targets are representable on mobile. Never treat an
//! omitted field (including a key the user didn't select) as a deletion.
use super::*;
use rift_account::{Credentials, KeyBinding, KeyMaterial, Secret, SyncInput};
use std::collections::{BTreeMap, BTreeSet};

// An opaque object keeps secrets out of Kotlin data-class toString and
// Swift's generated address descriptions. Its Rust storage wipes on drop.
#[derive(uniffi::Object)]
pub struct MobileLogin {
    password: Zeroizing<String>,
    key: Zeroizing<String>,
    phrase: Zeroizing<String>,
    certificate: String,
}
impl MobileLogin {
    pub(super) fn has_password(&self) -> bool {
        !self.password.is_empty()
    }
}
#[uniffi::export]
impl MobileLogin {
    #[uniffi::constructor]
    pub fn new(
        password: String,
        private_key: String,
        passphrase: String,
        certificate: String,
    ) -> Arc<Self> {
        Arc::new(Self {
            password: Zeroizing::new(password),
            key: Zeroizing::new(private_key),
            phrase: Zeroizing::new(passphrase),
            certificate,
        })
    }
    pub fn password(&self) -> String {
        self.password.to_string()
    }
    pub fn private_key(&self) -> String {
        self.key.to_string()
    }
    pub fn passphrase(&self) -> String {
        self.phrase.to_string()
    }
    pub fn certificate(&self) -> String {
        self.certificate.clone()
    }
}

#[derive(uniffi::Record, Clone)]
pub struct Address {
    pub label: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub login: Option<Arc<MobileLogin>>,
}

#[derive(uniffi::Record)]
pub struct AddressBook {
    pub hosts: Vec<Address>,
    pub uploaded: u32,
    pub revision: u64,
    pub conflicts: u32,
    pub skipped: u32,
}

#[derive(uniffi::Record)]
pub struct CredentialChoice {
    pub revision: u64,
    pub prefer_local: bool,
}

pub(super) type Endpoint = (String, String, u16);
impl Address {
    pub(super) fn endpoint(&self) -> Endpoint {
        (self.host.to_ascii_lowercase(), self.user.clone(), self.port)
    }
}
fn address(p: &ConnectionProfile) -> Option<Address> {
    let ConnectionConfig::Ssh(h) = &p.config else {
        return None;
    };
    if h.jump_host.is_some() || h.jump_profile_id.is_some() {
        return None;
    }
    Some(Address {
        label: p.name.clone(),
        host: h.host.clone(),
        port: h.port,
        user: h.username.clone(),
        login: None,
    })
}

fn add(store: &mut ProfileStore, h: &Address) -> Result<String> {
    let name = if h.label.trim().is_empty() {
        format!("{}@{}", h.user, h.host)
    } else {
        h.label.clone()
    };
    let id = store.next_unique_id(ProtocolKind::Ssh, &name);
    store.add(ConnectionProfile::new(
        id.clone(),
        name,
        ConnectionConfig::Ssh(SshConfig {
            host: h.host.clone(),
            port: h.port,
            username: h.user.clone(),
            ..Default::default()
        }),
    ))?;
    Ok(id)
}

fn login(data: &Credentials, id: &str, keys: bool) -> Result<Option<Arc<MobileLogin>>> {
    let pass = data.logins.get(id);
    let binding = data.profile_keys.get(id).filter(|_| keys);
    if pass.is_none() && binding.is_none() {
        return Ok(None);
    }
    let mut private = String::new();
    let mut cert = String::new();
    let mut phrase = String::new();
    if let Some(b) = binding {
        let file = data.keys.get(&b.id).context("私钥数据不完整")?;
        rift_ssh::requires_passphrase(&file.private)
            .map_err(|_| anyhow::anyhow!("无法识别同步的私钥"))?;
        private.clone_from(&file.private);
        cert.clone_from(&file.certificate);
        phrase.clone_from(&b.passphrase);
    }
    Ok(Some(MobileLogin::new(
        pass.map(|s| s.password.clone()).unwrap_or_default(),
        private,
        phrase,
        cert,
    )))
}

fn different(a: &MobileLogin, b: &MobileLogin, keys: bool) -> bool {
    (!a.password.is_empty() && !b.password.is_empty() && a.password != b.password)
        || (keys
            && !a.key.is_empty()
            && !b.key.is_empty()
            && (a.key.trim() != b.key.trim()
                || a.certificate != b.certificate
                || (!a.phrase.is_empty() && !b.phrase.is_empty() && a.phrase != b.phrase)))
}

fn apply(
    data: &mut Credentials,
    id: &str,
    at: &MobileLogin,
    keys: bool,
    prefer_local: bool,
) -> Result<bool> {
    let mut changed = false;
    let entry = data.logins.get(id);
    if !at.password.is_empty()
        && (entry.is_none() || prefer_local && entry.is_some_and(|s| s.password != *at.password))
    {
        data.logins.insert(
            id.into(),
            Secret {
                password: at.password(),
                username: String::new(),
                token: String::new(),
            },
        );
        changed = true;
    }
    if keys && !at.key.is_empty() {
        let old = data.profile_keys.get(id);
        let existing = old.and_then(|b| data.keys.get(&b.id));
        let same = existing
            .is_some_and(|e| e.private.trim() == at.key.trim() && e.certificate == at.certificate);
        if same {
            if let Some(b) = data.profile_keys.get_mut(id)
                && !at.phrase.is_empty()
                && (b.passphrase.is_empty() || prefer_local && b.passphrase != *at.phrase)
            {
                b.passphrase = at.passphrase();
                changed = true;
            }
        } else if old.is_none() || prefer_local {
            let private = Zeroizing::new(at.key.trim().replace("\r\n", "\n") + "\n");
            rift_ssh::requires_passphrase(&private)
                .map_err(|_| anyhow::anyhow!("无法识别本机私钥"))?;
            let public = rift_ssh::public_key_from_identity(&private).unwrap_or_default();
            let kid = data.register(KeyMaterial {
                private: private.to_string(),
                public,
                certificate: at.certificate(),
            })?;
            data.profile_keys.insert(
                id.into(),
                KeyBinding {
                    id: kid,
                    passphrase: at.passphrase(),
                },
            );
            changed = true;
        }
    }
    Ok(changed)
}

/// Kept separate from the UI so Android and iOS have identical conflict,
/// opt-in and duplicate-target rules.
struct Plan {
    ids: BTreeMap<Endpoint, String>,
    ambiguous: BTreeSet<Endpoint>,
    conflicts: u32,
    uploaded: u32,
}
impl Plan {
    fn make(
        store: &mut ProfileStore,
        data: &mut Credentials,
        local: &[Address],
        upload: bool,
        keys: bool,
        reviewed: Option<bool>,
    ) -> Result<Self> {
        ensure!(local.len() <= 2048, "地址数量过多");
        let mut ids = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for p in store.profiles() {
            if let Some(h) = address(p)
                && ids.insert(h.endpoint(), p.id.clone()).is_some()
            {
                ambiguous.insert(h.endpoint());
            }
        }
        for h in local {
            if !seen.insert(h.endpoint()) {
                ambiguous.insert(h.endpoint());
            }
        }
        let mut uploaded = 0;
        let mut conflicts = 0;
        for h in local {
            if ambiguous.contains(&h.endpoint()) {
                continue;
            }
            let mut changed = false;
            let id = match ids.get(&h.endpoint()) {
                Some(id) => id.clone(),
                None if upload => {
                    let id = add(store, h)?;
                    ids.insert(h.endpoint(), id.clone());
                    changed = true;
                    id
                }
                None => continue,
            };
            if let Some(local) = &h.login {
                let remote = login(data, &id, keys)?;
                if reviewed.is_none() && remote.is_some_and(|ref r| different(local, r, keys)) {
                    conflicts += 1;
                    continue;
                }
                if upload {
                    changed |= apply(data, &id, local, keys, reviewed == Some(true))?;
                }
            }
            uploaded += u32::from(changed);
        }
        data.keys.retain(|id, _| {
            data.profile_keys
                .values()
                .chain(data.identity_keys.values())
                .any(|b| b.id == *id)
        });
        Ok(Self {
            ids,
            ambiguous,
            conflicts,
            uploaded,
        })
    }
    fn book(
        self,
        records: &ProfileStore,
        data: &Credentials,
        keys: bool,
        revision: u64,
    ) -> Result<AddressBook> {
        let mut hosts = Vec::new();
        if self.conflicts == 0 {
            for p in records.profiles() {
                if let Some(mut h) = address(p)
                    && !self.ambiguous.contains(&h.endpoint())
                    && self.ids.get(&h.endpoint()) == Some(&p.id)
                {
                    h.login = login(data, &p.id, keys)?;
                    hosts.push(h)
                }
            }
        }
        Ok(AddressBook {
            hosts,
            uploaded: if self.conflicts == 0 {
                self.uploaded
            } else {
                0
            },
            revision,
            conflicts: self.conflicts,
            skipped: self.ambiguous.len() as u32,
        })
    }
}

pub(super) async fn sync(
    a: &Account,
    local: &[Address],
    upload: bool,
    keys: bool,
    choice: Option<CredentialChoice>,
    checkpoint: Option<&automatic::Checkpoint>,
) -> Result<AddressBook> {
    let (mut records, mut creds, mut revision) = a.pull_saved(keys).await?;
    let filtered;
    let local = if let Some(base) = checkpoint {
        ensure!(
            base.revision.is_none_or(|v| revision >= v),
            "云端连接库版本已回退，已暂停自动同步"
        );
        // A missing remote host or password is not permission to republish
        // a stale phone copy. Explicit merges retain their original behavior.
        let present = records
            .profiles()
            .iter()
            .filter_map(|p| address(p).map(|h| (h.endpoint(), creds.logins.contains_key(&p.id))))
            .collect::<BTreeMap<_, _>>();
        filtered = base.publishable(local, &present);
        &filtered
    } else {
        local
    };
    if let Some(c) = &choice {
        ensure!(
            c.revision == revision && (upload || !c.prefer_local),
            "连接库已变化，请重新核对凭据"
        )
    }
    let plan = Plan::make(
        &mut records,
        &mut creds,
        local,
        upload,
        keys,
        choice.map(|v| v.prefer_local),
    )?;
    if plan.conflicts == 0 && plan.uploaded > 0 {
        let SyncResult::Applied {
            library,
            credentials,
            revision: v,
            ..
        } = a
            .save_snapshot(SyncInput::saved(&records, &creds, keys), revision)
            .await?
        else {
            anyhow::bail!("连接库已变化，请重新获取后再合并")
        };
        records = library;
        creds = credentials;
        revision = v;
    }
    plan.book(&records, &creds, keys, revision)
}

#[test]
fn ssh_additions_never_change_existing_entries_or_bypass_jump_rules() {
    let mut s = ProfileStore::with_starter_profiles();
    let mut data = Credentials::default();
    let host = Address {
        label: "demo".into(),
        host: "host.example".into(),
        port: 22,
        login: None,
        user: "tester".into(),
    };
    let jump = ConnectionProfile::new(
        "jump",
        "jump",
        ConnectionConfig::Ssh(SshConfig {
            username: "tester".into(),
            host: "host.example".into(),
            jump_host: Some("example.org".into()),
            ..Default::default()
        }),
    );
    s.add(jump.clone()).unwrap();
    assert!(address(&jump).is_none());
    assert_eq!(
        Plan::make(
            &mut s,
            &mut data,
            &[host.clone(), host.clone()],
            true,
            false,
            None
        )
        .unwrap()
        .uploaded,
        0
    );
    assert_eq!(
        Plan::make(
            &mut s,
            &mut data,
            std::slice::from_ref(&host),
            true,
            false,
            None
        )
        .unwrap()
        .uploaded,
        1
    );
    assert_eq!(
        Plan::make(
            &mut s,
            &mut data,
            &[Address {
                label: "new".into(),
                ..host
            }],
            true,
            false,
            None
        )
        .unwrap()
        .uploaded,
        0
    );
    assert_eq!(s.len(), 3);
    assert_eq!(s.get("jump"), Some(&jump));
    assert_eq!(
        s.profiles()
            .iter()
            .filter_map(address)
            .next()
            .unwrap()
            .label,
        "demo"
    );
}

//! Shared, user-approved profile merge. The transport only sees an opaque envelope.
#[cfg(test)]
mod credential_tests;
mod credentials;
pub mod crypto;
pub use credentials::{Credentials, KeyBinding, KeyMaterial, Secret, SharedLogin};
use credentials::{Merge, Tags, same_destination};
pub const MAX_DOCUMENT: usize = 2 * 1024 * 1024;
use anyhow::{Result, bail, ensure};
use crypto::{open, seal};
use rift_core::{ConnectionConfig, ConnectionProfile, ProfileStore, SshAuth, SyncIndex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Library {
    profiles: BTreeMap<String, ConnectionProfile>,
    groups: BTreeSet<String>,
    // 0.3 documents have no extension. Legacy readers reject unknown fields
    // and therefore cannot silently discard a vault on their next write.
    #[serde(default, skip_serializing_if = "Credentials::is_empty")]
    credentials: Credentials,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Prefer {
    Local,
    Cloud,
}

/// Applies only to the exact two versions that the user reviewed.
#[derive(Clone)]
pub struct Review {
    pub names: Vec<String>,
    pub deletions: usize,
    version: u64,
    fingerprint: String,
}
impl Review {
    fn conflict(&mut self, label: &str, deletion: bool) {
        self.deletions += usize::from(deletion);
        self.names.push(label.to_owned());
    }
}
pub enum SyncResult {
    Review(Review),
    Applied {
        library: ProfileStore,
        credentials: Box<Credentials>,
        revision: u64,
        uploaded: bool,
        changed: usize,
    },
}

fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn portable(profile: &ConnectionProfile) -> Option<ConnectionProfile> {
    let mut p = profile.clone();
    p.notes.clear();
    match &mut p.config {
        ConnectionConfig::LocalTerminal(_) => return None,
        ConnectionConfig::Ssh(s) => {
            s.auth = SshAuth::Agent;
            s.terminal_target = None;
        }
        ConnectionConfig::Sftp(s) => s.auth = SshAuth::Agent,
        ConnectionConfig::S3(s) => s.access_key_id = None,
        ConnectionConfig::Smb(_) => {}
    }
    Some(p)
}

fn keep_local_fields(
    mut remote: ConnectionProfile,
    original: Option<&ConnectionProfile>,
) -> ConnectionProfile {
    let Some(local) = original else { return remote };
    remote.notes.clone_from(&local.notes);
    if !same_destination(&remote, local) {
        return remote;
    }
    match (&mut remote.config, &local.config) {
        (ConnectionConfig::Ssh(new), ConnectionConfig::Ssh(old)) => {
            new.auth.clone_from(&old.auth);
            new.terminal_target.clone_from(&old.terminal_target);
        }
        (ConnectionConfig::Sftp(new), ConnectionConfig::Sftp(old)) => {
            new.auth.clone_from(&old.auth)
        }
        (ConnectionConfig::S3(new), ConnectionConfig::S3(old)) => {
            new.access_key_id.clone_from(&old.access_key_id)
        }
        _ => {}
    }
    remote
}

impl Library {
    fn local(store: &ProfileStore) -> Self {
        let profiles = store
            .profiles()
            .iter()
            .filter_map(portable)
            .map(|p| (p.id.clone(), p))
            .collect();
        Self {
            profiles,
            groups: store.groups().clone(),
            credentials: Credentials::default(),
        }
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.profiles.len() <= 2048 && self.groups.len() <= 1024,
            "连接库超过个人服务上限"
        );
        self.credentials.validate(&self.profiles)?;
        for (id, p) in &self.profiles {
            ensure!(
                id == &p.id && portable(p).as_ref() == Some(p),
                "连接库包含不可同步的字段"
            );
            ensure!(
                !id.chars().any(char::is_control) && !p.name.chars().any(char::is_control),
                "连接名称无效"
            );
            p.validate()?;
        }
        Ok(())
    }
    fn index(&self, device: String, revision: u64) -> Result<SyncIndex> {
        let mut items = BTreeMap::new();
        for (id, p) in &self.profiles {
            items.insert(digest(id), digest(serde_json::to_vec(p)?));
        }
        Ok(SyncIndex {
            device,
            revision,
            items,
            groups: self.groups.iter().map(digest).collect(),
            credential_tags: BTreeMap::new(),
        })
    }
}

fn merge(
    base: &SyncIndex,
    local: &Library,
    remote: &Library,
    decision: Option<Prefer>,
    review: &mut Review,
) -> Result<Library> {
    let mut merged = Library::default();
    let keys: BTreeSet<_> = local
        .profiles
        .keys()
        .chain(remote.profiles.keys())
        .collect();
    for key in keys {
        let a = local.profiles.get(key);
        let b = remote.profiles.get(key);
        let old = base.items.get(&digest(key));
        let fingerprint = |value: Option<&ConnectionProfile>| -> Result<Option<String>> {
            value
                .map(|v| Ok(digest(serde_json::to_vec(v)?)))
                .transpose()
        };
        let chosen = if a == b {
            a
        } else if a.zip(b).is_some_and(|(a, b)| !same_destination(a, b))
            && (local.credentials.has_profile(key) || remote.credentials.has_profile(key))
        {
            review.conflict(&format!("{} · 登录目标已变更", a.unwrap().name), false);
            if decision == Some(Prefer::Cloud) {
                b
            } else {
                a
            }
        } else if old.is_some() && (a.is_none() || b.is_none()) {
            // Never silently propagate a deletion, even in automatic mode.
            review.deletions += 1;
            review.names.push(a.or(b).unwrap().name.clone());
            if decision == Some(Prefer::Cloud) {
                b
            } else {
                a
            }
        } else if fingerprint(a)?.as_ref() == old {
            b
        } else if fingerprint(b)?.as_ref() == old {
            a
        } else {
            review.names.push(a.or(b).unwrap().name.clone());
            if decision == Some(Prefer::Cloud) {
                b
            } else {
                a
            }
        };
        if let Some(p) = chosen {
            merged.profiles.insert(key.clone(), p.clone());
        }
    }
    for group in local.groups.union(&remote.groups) {
        let a = local.groups.contains(group);
        let b = remote.groups.contains(group);
        let existed = base.groups.contains(&digest(group));
        if a && b || !existed {
            merged.groups.insert(group.clone());
        }
    }
    merged
        .groups
        .extend(merged.profiles.values().filter_map(|p| p.group.clone()));
    Ok(merged)
}
pub fn needs_sync(store: &ProfileStore, device: String, revision: u64) -> bool {
    let Some(old) = store.sync_index() else {
        return true;
    };
    if old.device != device || revision != old.revision {
        return true;
    }
    let now = Library::local(store);
    now.index(device, old.revision)
        .is_ok_and(|new| new.items != old.items || new.groups != old.groups)
}

/// A missing selection preserves cloud credentials on metadata-only clients.
pub struct SyncInput<'a> {
    pub store: &'a ProfileStore,
    pub credentials: Option<&'a Credentials>,
    pub include_keys: bool,
}

impl<'a> SyncInput<'a> {
    pub fn profiles(store: &'a ProfileStore) -> Self {
        Self {
            store,
            credentials: None,
            include_keys: false,
        }
    }
    pub fn saved(
        store: &'a ProfileStore,
        credentials: &'a Credentials,
        include_keys: bool,
    ) -> Self {
        Self {
            store,
            credentials: Some(credentials),
            include_keys,
        }
    }
}

/// Stage an encrypted upload and the local result together. The caller must
/// obtain a matching CAS acknowledgement before applying any staged change.
pub fn prepare(
    input: SyncInput<'_>,
    device: String,
    group: &[u8; 32],
    context: impl Fn(u64) -> String,
    revision: u64,
    envelope: Option<String>,
    resolution: Option<(Review, Prefer)>,
) -> Result<(SyncResult, Option<String>)> {
    let SyncInput {
        store,
        credentials,
        include_keys,
    } = input;
    let empty = SyncIndex::default();
    let base = store
        .sync_index()
        .filter(|idx| idx.device == device)
        .unwrap_or(&empty);
    let mut local = Library::local(store);
    if let Some(data) = credentials {
        local.credentials = data.clone();
        if !include_keys {
            local.credentials.omit_keys();
        }
    }
    local.validate()?;
    ensure!(
        revision >= base.revision,
        "云端版本早于本机上次同步，已停止"
    );
    let cloud = match envelope {
        Some(ciphertext) => open::<Library>(group, &context(revision), &ciphertext)?,
        None if revision == 0 => Library::default(),
        _ => bail!("云端连接库不完整"),
    };
    cloud.validate()?;
    let tags = Tags::new(group, &device);
    let mut review = Review {
        names: Vec::new(),
        deletions: 0,
        version: revision,
        fingerprint: tags.sign(&(&local, &cloud, include_keys, base))?,
    };
    let prefer = resolution
        .filter(|(r, _)| r.version == revision && r.fingerprint == review.fingerprint)
        .map(|(_, choice)| choice);
    let mut merged = merge(base, &local, &cloud, prefer, &mut review)?;
    let mut plan = Merge {
        base,
        tags: &tags,
        prefer,
        review: &mut review,
        include_keys,
        active: credentials.is_some(),
        markers: BTreeMap::new(),
        changed: 0,
    };
    plan.merge_credentials(&local, &cloud, &mut merged)?;
    let credential_changes = plan.changed;
    let markers = plan.markers;
    if !review.names.is_empty() && prefer.is_none() {
        return Ok((SyncResult::Review(review), None));
    }
    merged.validate()?;
    let uploaded = merged != cloud;
    let next = revision
        .checked_add(u64::from(uploaded))
        .ok_or_else(|| anyhow::anyhow!("云端版本异常"))?;
    let mut idx = merged.index(device, next)?;
    idx.credential_tags = markers;
    let changed = credential_changes
        + merged
            .profiles
            .iter()
            .filter(|(id, p)| local.profiles.get(*id) != Some(*p))
            .count()
        + local
            .profiles
            .keys()
            .filter(|id| !merged.profiles.contains_key(*id))
            .count();
    let mut ordered = Vec::new();
    for p in store.profiles() {
        if let Some(item) = merged.profiles.get(&p.id) {
            ordered.push(keep_local_fields(item.clone(), Some(p)));
        }
    }
    ordered.extend(
        merged
            .profiles
            .values()
            .filter(|p| store.get(&p.id).is_none())
            .cloned(),
    );
    let library = store.with_synced_profiles(ordered, &merged.groups, idx)?;

    let payload = if uploaded {
        let sealed = seal(group, &context(next), &merged)?;
        ensure!(sealed.len() <= MAX_DOCUMENT, "加密后的连接库不能超过 2 MiB");
        Some(sealed)
    } else {
        None
    };
    let mut result = if credentials.is_some() {
        merged.credentials
    } else {
        Credentials::default()
    };
    if !include_keys {
        result.omit_keys();
    }
    Ok((
        SyncResult::Applied {
            credentials: Box::new(result),
            library,
            revision: next,
            uploaded,
            changed,
        },
        payload,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rift_core::{LocalTerminalConfig, S3Config, SshConfig};
    #[test]
    fn excludes_local_commands_key_paths_and_login_hints() {
        let mut store = ProfileStore::new_in_memory();
        store
            .add(ConnectionProfile::new(
                "local",
                "本地",
                ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                    args: vec!["secret-shell-command".into()],
                    ..Default::default()
                }),
            ))
            .unwrap();
        let mut ssh = ConnectionProfile::new(
            "ssh",
            "主机",
            ConnectionConfig::Ssh(SshConfig {
                host: "example.test".into(),
                username: "demo".into(),
                auth: SshAuth::PrivateKey {
                    key_path: "secret-path".into(),
                    has_passphrase: true,
                },
                ..Default::default()
            }),
        );
        ssh.notes = "secret-note".into();
        store.add(ssh.clone()).unwrap();
        store
            .add(ConnectionProfile::new(
                "bucket",
                "资料",
                ConnectionConfig::S3(S3Config {
                    bucket: "example".into(),
                    access_key_id: Some("secret-access".into()),
                    ..Default::default()
                }),
            ))
            .unwrap();
        let cloud = Library::local(&store);
        assert_eq!(cloud.profiles.len(), 2);
        assert!(!serde_json::to_string(&cloud).unwrap().contains("secret"));
        let p = cloud.profiles["ssh"].clone();
        assert_eq!(keep_local_fields(p.clone(), Some(&ssh)), ssh);
        let mut other = p;
        if let ConnectionConfig::Ssh(cfg) = &mut other.config {
            cfg.host = "elsewhere.test".into();
        }
        assert!(matches!(
            keep_local_fields(other, Some(&ssh)).config,
            ConnectionConfig::Ssh(SshConfig {
                auth: SshAuth::Agent,
                ..
            })
        ));
    }
}

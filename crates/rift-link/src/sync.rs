//! Per-connection three-way merge with an encrypted, compare-and-swap cloud
//! revision. Devices never upload launch commands or login configuration.
use crate::{
    Link,
    crypto::{open, seal},
    protocol::{MAX_DOCUMENT, Reply, Request},
};
use anyhow::{Result, bail, ensure};
use rift_core::{ConnectionConfig, ConnectionProfile, ProfileStore, SshAuth, SyncIndex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Library {
    profiles: BTreeMap<String, ConnectionProfile>,
    groups: BTreeSet<String>,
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
pub enum SyncResult {
    Review(Review),
    Applied {
        library: ProfileStore,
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
    match (&mut remote.config, &local.config) {
        (ConnectionConfig::Ssh(new), ConnectionConfig::Ssh(old))
            if new.host == old.host
                && new.port == old.port
                && new.username == old.username
                && new.jump_host == old.jump_host
                && new.jump_profile_id == old.jump_profile_id =>
        {
            new.auth.clone_from(&old.auth);
            new.terminal_target.clone_from(&old.terminal_target);
        }
        (ConnectionConfig::Sftp(new), ConnectionConfig::Sftp(old))
            if new.host == old.host && new.port == old.port && new.username == old.username =>
        {
            new.auth.clone_from(&old.auth);
        }
        (ConnectionConfig::S3(new), ConnectionConfig::S3(old))
            if new.endpoint == old.endpoint
                && new.bucket == old.bucket
                && new.use_tls == old.use_tls =>
        {
            new.access_key_id.clone_from(&old.access_key_id);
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
        }
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            self.profiles.len() <= 2048 && self.groups.len() <= 1024,
            "连接库超过个人服务上限"
        );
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
impl Link {
    fn library_context(&self, revision: u64) -> String {
        format!("rift/1/{}/library/{revision}", self.device.server.id)
    }
    pub fn needs_sync(&self, store: &ProfileStore) -> bool {
        let Some(old) = store.sync_index() else {
            return true;
        };
        let device = self.device.id().to_string();
        if old.device != device || self.directory().revision != old.revision {
            return true;
        }
        Library::local(store)
            .index(device, old.revision)
            .is_ok_and(|new| &new != old)
    }

    pub async fn sync(
        &self,
        store: &ProfileStore,
        resolution: Option<(Review, Prefer)>,
    ) -> Result<SyncResult> {
        let device = self.device.id().to_string();
        let empty = SyncIndex::default();
        let base = store
            .sync_index()
            .filter(|idx| idx.device == device)
            .unwrap_or(&empty);
        let local = Library::local(store);
        local.validate()?;
        let Reply::Document { revision, envelope } = self.rpc(Request::Get).await? else {
            bail!("未获取到云端连接库")
        };
        ensure!(
            revision >= base.revision,
            "云端版本早于本机上次同步，已停止"
        );
        let cloud = match envelope {
            Some(ciphertext) => open::<Library>(
                &self.device.group,
                &self.library_context(revision),
                &ciphertext,
            )?,
            None if revision == 0 => Library::default(),
            _ => bail!("云端连接库不完整"),
        };
        cloud.validate()?;
        let mut review = Review {
            names: Vec::new(),
            deletions: 0,
            version: revision,
            fingerprint: digest(serde_json::to_vec(&local)?),
        };
        let prefer = resolution
            .filter(|(r, _)| r.version == revision && r.fingerprint == review.fingerprint)
            .map(|(_, choice)| choice);
        let merged = merge(base, &local, &cloud, prefer, &mut review)?;
        if !review.names.is_empty() && prefer.is_none() {
            return Ok(SyncResult::Review(review));
        }
        merged.validate()?;
        let uploaded = merged != cloud;
        let next = revision + u64::from(uploaded);
        let idx = merged.index(device, next)?;
        let changed = merged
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
        if uploaded {
            let sealed = seal(&self.device.group, &self.library_context(next), &merged)?;
            ensure!(sealed.len() <= MAX_DOCUMENT, "加密后的连接库不能超过 2 MiB");
            match self
                .rpc(Request::Put {
                    base: revision,
                    envelope: sealed,
                })
                .await?
            {
                Reply::Saved { revision } if revision == next => {}
                Reply::Conflict => bail!("另一台设备刚更新了连接库，请重新同步"),
                _ => bail!("云端未确认同步结果"),
            }
            self.refresh();
        }
        Ok(SyncResult::Applied {
            library,
            revision: next,
            uploaded,
            changed,
        })
    }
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

//! Foreground-only mobile sync. Activation lives in device-protected storage,
//! bound to one paired identity. Neither passwords nor keys enter the cursor.
use super::*;
use address::Endpoint;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const SLOT: &str = "foreground-sync-v1";
const INACTIVE: &str = "本机尚未开启自动同步";

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct Checkpoint {
    pub(super) binding: String,
    pub(super) enabled: bool,
    pub(super) revision: Option<u64>,
    // Whether an endpoint previously had a saved password. Endpoints stay
    // protected by the mobile host's encrypted AccountStorage.
    seen: Vec<(Endpoint, bool)>,
}
impl Checkpoint {
    pub(super) fn load(phone: &MobileAccount) -> Result<Option<Self>> {
        phone
            .storage
            .read(SLOT)?
            .map(|v| serde_json::from_str(&v).context("自动同步记录不可读"))
            .transpose()
    }
    fn save(&self, phone: &MobileAccount) -> Result<()> {
        let text = Zeroizing::new(serde_json::to_string(self)?);
        phone.storage.write(SLOT, Some(&text))
    }
    pub(super) fn publishable(
        &self,
        local: &[Address],
        cloud: &BTreeMap<Endpoint, bool>,
    ) -> Vec<Address> {
        let known: BTreeMap<_, _> = self.seen.iter().cloned().collect();
        local
            .iter()
            .filter_map(|h| {
                let mut item = h.clone();
                if let Some(&had_password) = known.get(&h.endpoint()) {
                    let &has_password = cloud.get(&h.endpoint())?;
                    if had_password && !has_password {
                        item.login = None;
                    }
                }
                Some(item)
            })
            .collect()
    }
    fn stage(&mut self, local: &[Address], book: &mut AddressBook, automatic: bool) {
        let here: BTreeSet<_> = local.iter().map(Address::endpoint).collect();
        let known: BTreeMap<_, _> = self.seen.drain(..).collect();
        let mut next = BTreeMap::new();
        for h in &book.hosts {
            let key = h.endpoint();
            let password = h.login.as_ref().is_some_and(|v| v.has_password());
            next.insert(
                key.clone(),
                password || (here.contains(&key) && known.get(&key) == Some(&true)),
            );
        }
        for key in &here {
            if let Some(password) = known.get(key) {
                next.entry(key.clone()).or_insert(*password);
            }
        }
        if automatic {
            // Removing a phone bookmark is local-only. Do not restore it
            // every minute or delete a matching desktop bookmark.
            book.hosts
                .retain(|h| here.contains(&h.endpoint()) || !known.contains_key(&h.endpoint()));
        }
        self.seen = next.into_iter().collect();
        self.revision = Some(book.revision);
    }
}

impl MobileAccount {
    pub(super) fn stop_automatic(&self) -> Result<(), MobileError> {
        self.staged.lock().unwrap().take();
        self.storage.write(SLOT, None).map_err(fail)
    }
    pub(super) async fn sync_inner(
        &self,
        a: &Account,
        local: Vec<Address>,
        upload: bool,
        keys: bool,
        choice: Option<CredentialChoice>,
        auto: bool,
    ) -> Result<AddressBook> {
        self.staged.lock().unwrap().take();
        ensure!(local.len() <= 2048, "地址数量过多");
        let binding = a.sync_binding()?;
        let mut state = Checkpoint::load(self)?.filter(|s| s.enabled && s.binding == binding);
        ensure!(
            !auto || (state.is_some() && upload && !keys && choice.is_none()),
            INACTIVE
        );
        let mut book = address::sync(
            a,
            &local,
            upload,
            keys,
            choice,
            state.as_ref().filter(|_| auto),
        )
        .await?;
        if let Some(base) = &mut state
            && book.conflicts == 0
        {
            base.stage(&local, &mut book, auto);
            *self.staged.lock().unwrap() = state;
        }
        Ok(book)
    }
}

#[uniffi::export]
impl MobileAccount {
    /// Probing an unconfigured installation never starts a Route connection.
    pub fn resume_automatic(&self) -> Result<Option<AccountInfo>, MobileError> {
        if !Checkpoint::load(self)
            .map_err(fail)?
            .is_some_and(|c| c.enabled)
        {
            return Ok(None);
        }
        let info = self.resume()?;
        if let Some(status) = &info
            && !status.note.is_empty()
        {
            return Err(fail(status.note.clone()));
        }
        Ok(info.filter(|s| s.paired && s.auto_sync))
    }
    pub fn set_auto_sync(&self, enabled: bool) -> Result<(), MobileError> {
        let session = self.lock()?;
        let a = session.as_ref().ok_or_else(|| fail(INACTIVE))?;
        let binding = a.sync_binding().map_err(fail)?;
        let mut c = Checkpoint::load(self)
            .map_err(fail)?
            .filter(|c| c.binding == binding)
            .unwrap_or_else(|| Checkpoint {
                binding,
                enabled,
                revision: None,
                seen: Vec::new(),
            });
        self.staged.lock().unwrap().take();
        c.enabled = enabled;
        c.save(self).map_err(fail)
    }
    /// Force on initial foreground entry and local changes. Idle passes only
    /// fetch a revision. Automatic passes always omit SSH key material.
    pub fn automatic_addresses(
        &self,
        local: Vec<Address>,
        force: bool,
    ) -> Result<Option<AddressBook>, MobileError> {
        let current = self.lock()?;
        self.execute(async {
            let a = current.as_ref().context(INACTIVE)?;
            let saved = Checkpoint::load(self)?.context(INACTIVE)?;
            ensure!(
                saved.enabled && saved.binding == a.sync_binding()?,
                INACTIVE
            );
            if !force && let Some(revision) = saved.revision {
                let remote = a.directory().await?.revision;
                ensure!(remote >= revision, "云端连接库版本已回退，已暂停自动同步");
                if remote == revision {
                    return Ok(None);
                }
            }
            self.sync_inner(a, local, true, false, None, true)
                .await
                .map(Some)
        })
    }
    /// Commit only after the native host atomically stored the imported
    /// addresses. A failed save or a concurrent edit remains retryable.
    pub fn acknowledge_addresses(&self, revision: u64) -> Result<(), MobileError> {
        let current = self.lock()?;
        let Some(next) = self.staged.lock().unwrap().take() else {
            return Ok(());
        };
        let a = current.as_ref().ok_or_else(|| fail(INACTIVE))?;
        if next.revision != Some(revision) || a.sync_binding().map_err(fail)? != next.binding {
            return Err(fail("本机同步记录已变化，请重试"));
        }
        next.save(self).map_err(fail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automation_never_republishes_removed_hosts_or_passwords() {
        let h = Address {
            host: "server.invalid".into(),
            user: "test".into(),
            port: 22,
            label: String::new(),
            login: Some(address::MobileLogin::new(
                "fixture".into(),
                String::new(),
                String::new(),
                String::new(),
            )),
        };
        let mut base = Checkpoint {
            binding: "fixture".into(),
            enabled: true,
            revision: Some(1),
            seen: vec![(h.endpoint(), true)],
        };
        let local = std::slice::from_ref(&h);
        assert!(base.publishable(local, &BTreeMap::new()).is_empty());
        let cloud = BTreeMap::from([(h.endpoint(), false)]);
        assert!(base.publishable(local, &cloud)[0].login.is_none());
        let mut book = AddressBook {
            hosts: Vec::new(),
            uploaded: 0,
            revision: 2,
            conflicts: 0,
            skipped: 0,
        };
        base.stage(local, &mut book, true);
        assert!(base.publishable(local, &cloud)[0].login.is_none());
        base.stage(&[], &mut book, true);
        assert!(base.publishable(local, &cloud)[0].login.is_some());
    }
}

//! Optional mobile sync. The FFI only accepts address records. SSH passwords,
//! private keys, non-SSH profiles and jump chains never enter the mobile list.
use super::{MobileError, fail};
use anyhow::{Context, Result, ensure};
use rift_account::{Account, Login, SyncResult, Vault};
use rift_core::{ConnectionConfig, ConnectionProfile, ProfileStore, ProtocolKind, SshConfig};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

#[uniffi::export(callback_interface)]
pub trait AccountStorage: Send + Sync {
    /// Empty means missing. None means locked or corrupt, never overwrite it.
    fn read_slot(&self, slot: String) -> Option<String>;
    fn write_slot(&self, slot: String, value: Option<String>) -> bool;
}
struct Protected(Box<dyn AccountStorage>);
impl Vault for Protected {
    fn read(&self, slot: &str) -> Result<Option<Zeroizing<String>>> {
        let s = self
            .0
            .read_slot(slot.into())
            .context("设备加密存储不可用")?;
        Ok((!s.is_empty()).then(|| Zeroizing::new(s)))
    }
    fn write(&self, slot: &str, value: Option<&str>) -> Result<()> {
        ensure!(
            self.0.write_slot(slot.into(), value.map(String::from)),
            "未能保存设备授权"
        );
        Ok(())
    }
}

#[derive(uniffi::Record)]
pub struct AccountPeer {
    pub id: Vec<u8>,
    pub label: String,
    pub local: bool,
    pub owner: bool,
}

#[derive(uniffi::Record)]
pub struct AccountInfo {
    pub peers: Vec<AccountPeer>,
    pub display_name: String,
    pub origin: String,
    pub fingerprint: String,
    pub sync_enabled: bool,
    pub initialized: bool,
    pub paired: bool,
    pub owner: bool,
    pub revision: u64,
    pub note: String,
}

#[derive(uniffi::Record, Clone)]
pub struct Address {
    pub label: String,
    pub host: String,
    pub port: u16,
    pub user: String,
}
#[derive(uniffi::Record)]
pub struct AddressBook {
    pub hosts: Vec<Address>,
    pub uploaded: u32,
    pub revision: u64,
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
    })
}
fn add_bookmarks(store: &mut ProfileStore, hosts: Vec<Address>) -> Result<u32> {
    let mut count = 0;
    ensure!(hosts.len() <= 2048, "地址数量过多");
    for h in hosts {
        if store.profiles().iter().any(|p| {
            matches!(&p.config,ConnectionConfig::Ssh(s)
            if s.host.eq_ignore_ascii_case(&h.host) && s.username==h.user && s.port==h.port
                && s.jump_host.is_none() && s.jump_profile_id.is_none())
        }) {
            continue;
        }
        let name = if h.label.trim().is_empty() {
            format!("{}@{}", h.user, h.host)
        } else {
            h.label
        };
        let id = store.next_unique_id(ProtocolKind::Ssh, &name);
        store.add(ConnectionProfile::new(
            id,
            name,
            ConnectionConfig::Ssh(SshConfig {
                host: h.host,
                port: h.port,
                username: h.user,
                ..Default::default()
            }),
        ))?;
        count += 1;
    }
    Ok(count)
}

#[derive(uniffi::Record)]
pub struct LoginPrompt {
    pub verify: bool,
    pub expires_ms: u32,
    pub fingerprint: String,
    pub app: String,
    pub permissions: Vec<String>,
}

#[derive(uniffi::Object)]
pub struct MobileAccount {
    client: &'static str,
    storage: Arc<Protected>,
    account: Mutex<Option<Arc<Account>>>,
    prompt: Mutex<Option<Login>>,
    cancel: Mutex<Option<oneshot::Sender<()>>>,
}
impl MobileAccount {
    fn lock(&self) -> Result<MutexGuard<'_, Option<Arc<Account>>>, MobileError> {
        self.account
            .try_lock()
            .map_err(|_| fail("请等待当前操作完成"))
    }
    fn execute<T>(&self, f: impl Future<Output = Result<T>>) -> Result<T, MobileError> {
        rift_ssh::runtime().map_err(fail)?.block_on(f).map_err(fail)
    }
    fn challenge(
        &self,
        f: impl Future<Output = Result<Login>>,
    ) -> Result<LoginPrompt, MobileError> {
        let (tx, rx) = oneshot::channel();
        *self.cancel.lock().unwrap() = Some(tx);
        let result = self.execute(async {
            tokio::select! {
                result=f=>result,
                _=rx=>anyhow::bail!("已取消登录"),
            }
        });
        let mut pending = self.cancel.lock().unwrap();
        if pending.take().is_none() {
            if let Ok(login) = result
                && let Ok(runtime) = rift_ssh::runtime()
            {
                runtime.spawn(login.cancel());
            }
            return Err(fail("已取消登录"));
        }
        let next = result?;
        let prompt = match &next {
            Login::Verify(first) => LoginPrompt {
                verify: true,
                expires_ms: 0,
                fingerprint: first.fingerprint(),
                app: String::new(),
                permissions: vec![],
            },
            Login::Consent(auth) => LoginPrompt {
                verify: false,
                expires_ms: auth.remaining().as_millis() as u32,
                fingerprint: auth.fingerprint().to_string(),
                app: auth.app_name().to_string(),
                permissions: auth
                    .permissions()
                    .map(|(scope, label)| format!("{label} · {scope}"))
                    .collect(),
            },
        };
        *self.prompt.lock().unwrap() = Some(next);
        Ok(prompt)
    }
    async fn info(a: &Account) -> Result<AccountInfo> {
        let mut info = AccountInfo {
            peers: Vec::new(),
            display_name: a.name().into(),
            origin: a.address().into(),
            sync_enabled: a.sync_enabled(),
            fingerprint: a.fingerprint(),
            initialized: a.initialized(),
            paired: false,
            owner: false,
            revision: 0,
            note: String::new(),
        };
        if a.paired()? {
            match a.directory().await {
                Ok(d) => {
                    info.initialized = true;
                    info.paired = true;
                    info.owner = d.devices.iter().any(|p| p.owner && p.this_device);
                    info.revision = d.revision;
                    info.peers = d
                        .devices
                        .into_iter()
                        .map(|p| AccountPeer {
                            id: p.id.to_vec(),
                            label: p.name,
                            local: p.this_device,
                            owner: p.owner,
                        })
                        .collect();
                }
                Err(e) => info.note = e.to_string(),
            }
        }
        Ok(info)
    }
}

#[uniffi::export]
impl MobileAccount {
    #[uniffi::constructor]
    pub fn new(storage: Box<dyn AccountStorage>) -> Arc<Self> {
        Arc::new(Self {
            client: if cfg!(target_os = "ios") {
                "rift-ios"
            } else {
                "rift-android"
            },
            storage: Arc::new(Protected(storage)),
            account: Mutex::default(),
            cancel: Mutex::default(),
            prompt: Mutex::default(),
        })
    }
    /// Called on demand from the account sheet, never from terminal startup.
    pub fn resume(&self) -> Result<Option<AccountInfo>, MobileError> {
        let mut current = self.lock()?;
        self.execute(async {
            if current.is_none() {
                *current = Account::restore(self.client, self.storage.clone())
                    .await?
                    .map(Arc::new);
            }
            match &*current {
                Some(a) => Ok(Some(Self::info(a).await?)),
                None => Ok(None),
            }
        })
    }

    pub fn saved_address(&self) -> Result<String, MobileError> {
        Ok(Account::last_address(&*self.storage)
            .map_err(fail)?
            .unwrap_or_default())
    }
    pub fn begin_login(
        &self,
        origin: String,
        sync: bool,
        recheck: bool,
    ) -> Result<LoginPrompt, MobileError> {
        let current = self.lock()?;
        if self.prompt.lock().unwrap().is_some() {
            return Err(fail("请先取消上次授权"));
        }
        if let Some(account) = current.as_ref() {
            if !sync || recheck || origin != account.address() {
                return Err(fail("请先退出当前账号"));
            }
            return self.challenge(Login::enable_sync(account.clone()));
        }
        self.challenge(Login::start(
            self.client,
            &origin,
            self.storage.clone(),
            sync,
            recheck,
        ))
    }
    pub fn verify_server(&self, pin: String) -> Result<LoginPrompt, MobileError> {
        let _guard = self.lock()?;
        let mut prompt = self.prompt.lock().unwrap();
        if !matches!(*prompt, Some(Login::Verify(_))) {
            return Err(fail("请重新连接服务器"));
        }
        let Some(Login::Verify(probe)) = prompt.take() else {
            unreachable!()
        };
        drop(prompt);
        self.challenge(probe.verify(&pin))
    }
    pub fn approve_login(
        &self,
        username: String,
        password: String,
    ) -> Result<AccountInfo, MobileError> {
        let password = Zeroizing::new(password);
        let mut current = self.lock()?;
        let mut prompt = self.prompt.lock().unwrap();
        if !matches!(*prompt, Some(Login::Consent(_))) {
            return Err(fail("请先核对服务器指纹和授权范围"));
        }
        let Some(Login::Consent(auth)) = prompt.take() else {
            unreachable!()
        };
        drop(prompt);
        self.execute(async {
            let account = Arc::new(auth.approve(&username, password).await?);
            *current = Some(account.clone());
            Self::info(&account).await
        })
    }
    pub fn cancel_login(&self) {
        if let Some(tx) = self.cancel.lock().unwrap().take() {
            let _ = tx.send(());
        }
        if let Some(prompt) = self.prompt.lock().unwrap().take()
            && let Ok(runtime) = rift_ssh::runtime()
        {
            runtime.spawn(prompt.cancel());
        }
    }
    pub fn sign_out(&self) -> Result<(), MobileError> {
        self.cancel_login();
        let Some(a) = self.lock()?.take() else {
            return Ok(());
        };
        self.execute(a.logout())
    }

    pub fn join(&self, name: String, code: Option<String>) -> Result<AccountInfo, MobileError> {
        let current = self.lock()?;
        let code = code.map(Zeroizing::new);
        self.execute(async {
            let a = current.as_ref().context("请先登录 Reign")?;
            if let Some(input) = &code {
                ensure!(!input.trim().is_empty(), "请输入配对码");
            }
            a.pair(&name, code.as_ref().map(|s| s.as_str())).await?;
            Self::info(a).await
        })
    }
    pub fn invite(&self) -> Result<String, MobileError> {
        let current = self.lock()?;
        self.execute(async {
            Ok(current
                .as_ref()
                .context("请先登录")?
                .invite()
                .await?
                .to_string())
        })
    }
    pub fn remove_device(&self, id: Vec<u8>) -> Result<AccountInfo, MobileError> {
        let current = self.lock()?;
        self.execute(async {
            let a = current.as_ref().context("请先登录")?;
            a.remove(id.as_slice().try_into()?).await?;
            Self::info(a).await
        })
    }
    pub fn leave(&self) -> Result<AccountInfo, MobileError> {
        let current = self.lock()?;
        self.execute(async {
            let a = current.as_ref().context("请先登录")?;
            a.leave().await?;
            Self::info(a).await
        })
    }
    /// Read a fresh snapshot. Only an explicit second action submits local
    /// addresses. Omitted profiles do not represent local deletions.
    pub fn sync_addresses(&self, add: Vec<Address>) -> Result<AddressBook, MobileError> {
        let current = self.lock()?;
        self.execute(async {
            let a = current.as_ref().context("请先登录")?;
            let (mut records, mut revision) = a.pull().await?;
            let uploaded = add_bookmarks(&mut records, add)?;
            if uploaded != 0 {
                let SyncResult::Applied {
                    library,
                    revision: v,
                    ..
                } = a.sync(&records, None).await?
                else {
                    anyhow::bail!("连接库已变化，请重新获取后再合并")
                };
                records = library;
                revision = v;
            }
            Ok(AddressBook {
                hosts: records.profiles().iter().filter_map(address).collect(),
                uploaded,
                revision,
            })
        })
    }
}

#[cfg(test)]
mod tests;

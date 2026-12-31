//! Optional mobile sync. Only a direct SSH destination can enter the phone's
//! protected store. Secrets are transported inside the encrypted library.
mod address;
mod automatic;
use super::{MobileError, fail};
use address::{Address, AddressBook, CredentialChoice};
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
    pub auto_sync: bool,
    pub initialized: bool,
    pub paired: bool,
    pub owner: bool,
    pub revision: u64,
    pub note: String,
}

#[derive(uniffi::Record)]
pub struct LinkTarget {
    pub destination: String,
    pub device: bool,
    pub switching: bool,
}

#[derive(uniffi::Record)]
pub struct LoginPrompt {
    pub link: Option<LinkTarget>,
    /// Set only after verification. This is a canonical address or an opaque
    /// Route ID, never the original link or a decrypted device endpoint.
    pub verified_address: Option<String>,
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
    staged: Mutex<Option<automatic::Checkpoint>>,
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
            Login::Link(link) => LoginPrompt {
                link: Some(LinkTarget {
                    destination: link.destination().to_owned(),
                    device: link.is_device(),
                    switching: link.switching(),
                }),
                verified_address: None,
                verify: false,
                expires_ms: 0,
                fingerprint: link.fingerprint().to_owned(),
                app: String::new(),
                permissions: vec![],
            },
            Login::Verify(first) => LoginPrompt {
                link: None,
                verified_address: None,
                verify: true,
                expires_ms: 0,
                fingerprint: first.fingerprint(),
                app: String::new(),
                permissions: vec![],
            },
            Login::Consent(auth) => LoginPrompt {
                verified_address: Some(auth.address().to_owned()),
                link: None,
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
    async fn info(&self, a: &Account) -> Result<AccountInfo> {
        let mut info = AccountInfo {
            peers: Vec::new(),
            display_name: a.name().into(),
            origin: a.address().into(),
            sync_enabled: a.sync_enabled(),
            auto_sync: false,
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
                    info.auto_sync = automatic::Checkpoint::load(self)?.is_some_and(|c| {
                        c.enabled && a.sync_binding().is_ok_and(|binding| c.binding == binding)
                    });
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
            staged: Mutex::default(),
            cancel: Mutex::default(),
            prompt: Mutex::default(),
        })
    }
    /// Explicit refresh. Foreground refresh additionally checks the saved authorization.
    pub fn resume(&self) -> Result<Option<AccountInfo>, MobileError> {
        let mut current = self.lock()?;
        self.execute(async {
            if current.is_none() {
                *current = Account::restore(self.client, self.storage.clone())
                    .await?
                    .map(Arc::new);
            }
            match &*current {
                Some(a) => Ok(Some(self.info(a).await?)),
                None => Ok(None),
            }
        })
    }

    pub fn saved_address(&self) -> Result<String, MobileError> {
        Ok(Account::last_address(&*self.storage)
            .map_err(fail)?
            .unwrap_or_default())
    }
    /// This is a Route public key, unrelated to SSH and library pairing.
    pub fn route_public_key(&self) -> Result<String, MobileError> {
        let _guard = self.lock()?;
        self.execute(Account::route_public_key(&*self.storage))
    }
    pub fn can_recheck(&self, origin: String) -> bool {
        Login::can_recheck(&origin)
    }
    /// Camera and image inputs are complete links only. Never probe a QR's
    /// content as an ordinary address if SDK parsing fails.
    pub fn preview_link(&self, text: String, sync: bool) -> Result<LoginPrompt, MobileError> {
        let text = Zeroizing::new(text);
        let current = self.lock()?;
        if current.is_some() || self.prompt.lock().unwrap().is_some() {
            return Err(fail("请先退出当前账号或取消正在进行的登录"));
        }
        self.challenge(async { Login::preview(self.client, &text, self.storage.clone(), sync) })
    }

    pub fn confirm_link(&self) -> Result<LoginPrompt, MobileError> {
        let _guard = self.lock()?;
        let mut prompt = self.prompt.lock().unwrap();
        if !matches!(*prompt, Some(Login::Link(_))) {
            return Err(fail("请先核对服务器链接"));
        }
        let Some(Login::Link(link)) = prompt.take() else {
            unreachable!()
        };
        drop(prompt);
        self.challenge(link.confirm())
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
        let origin = Zeroizing::new(origin);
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
            self.info(&account).await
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
        let mut current = self.lock()?;
        self.stop_automatic()?;
        let Some(a) = current.take() else {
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
            self.info(a).await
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
            self.info(a).await
        })
    }
    pub fn leave(&self) -> Result<AccountInfo, MobileError> {
        let current = self.lock()?;
        self.execute(async {
            let a = current.as_ref().context("请先登录")?;
            a.leave().await?;
            self.stop_automatic()
                .map_err(|_| anyhow::anyhow!("本机同步标记清除失败"))?;
            self.info(a).await
        })
    }
    /// A pull never publishes local data. Uploads require a separate action.
    pub fn sync_addresses(
        &self,
        local: Vec<Address>,
        upload: bool,
        include_keys: bool,
        choice: Option<CredentialChoice>,
    ) -> Result<AddressBook, MobileError> {
        let current = self.lock()?;
        self.execute(async {
            let a = current.as_ref().context("请先登录")?;
            self.sync_inner(a, local, upload, include_keys, choice, false)
                .await
        })
    }
}

#[cfg(test)]
mod tests;

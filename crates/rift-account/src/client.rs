//! Nothing starts until the user chooses Reign. OAuth authorizes the app,
//! a device key authorizes the device, and a separate group key opens data.
#[cfg(test)]
mod integration;
mod route;

use crate::wire::*;
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use reign_client::{ReignClient, TokenResponse, Tokens};
use rift_core::ProfileStore;
use rift_library::crypto::{open, random_key, seal};
pub use rift_library::{Prefer, Review, SyncResult};
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const DEFAULT_PORTAL: &str = "http://localhost:8780";
const SCOPES: &[&str] = &[
    "profile",
    "offline_access",
    "rift:connect",
    "rift:sync",
    "rift:manage",
];
const LOGIN: &str = "login-v1";
const MISMATCH: &str = "账号或服务身份已变化，请退出并核对同步服务";
const NO_DEVICE: &str = "请先将这台设备加入同步空间";

pub trait Vault: Send + Sync {
    /// Slots are scoped separately from SSH logins. Only OS protected storage is allowed.
    fn read(&self, slot: &str) -> Result<Option<Zeroizing<String>>>;
    fn write(&self, slot: &str, secret: Option<&str>) -> Result<()>;
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct Saved {
    client: String,
    issuer: String,
    namespace: String,
    server: Key,
    refresh: String,
}
#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct Device {
    identity: Identity,
    group: Key,
    owner: bool,
    #[serde(default)]
    pending: bool,
}
#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct Invitation {
    namespace: String,
    server: Key,
    temporary: Identity,
    wrap: Option<Key>,
}

#[derive(Debug)]
struct DeviceRejected;
impl std::fmt::Display for DeviceRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("配对码或设备授权已失效，请核对授权后重新配对")
    }
}
pub fn device_rejected(e: &anyhow::Error) -> bool {
    e.is::<DeviceRejected>()
}

struct Grant {
    tokens: Tokens,
    renew: Instant,
}
pub struct Account {
    client_id: &'static str,
    issuer: String,
    name: String,
    namespace: String,
    server: Key,
    initialized: std::sync::atomic::AtomicBool,
    client: ReignClient,
    vault: Arc<dyn Vault>,
    // One refresh and one in-flight device action. Never replay a rotated token.
    auth: Mutex<Option<Grant>>,
}
#[derive(Clone)]
pub struct Peer {
    pub id: Key,
    pub name: String,
    pub this_device: bool,
    pub owner: bool,
}
#[derive(Default, Clone)]
pub struct Directory {
    pub devices: Vec<Peer>,
    pub revision: u64,
}

impl Invitation {
    fn context(&self) -> String {
        format!(
            "rift/2/{}/{}/invite/{}",
            self.namespace,
            fingerprint(&self.server),
            B64.encode(self.temporary.public)
        )
    }
    fn decode(code: &str) -> Result<Self> {
        let bad = || anyhow!("请使用 Rift 主设备生成的 Reign 配对码");
        ensure!(code.len() <= 4096, "配对码过长");
        let raw = Zeroizing::new(
            B64.decode(code.trim().strip_prefix("rift2.").ok_or_else(bad)?)
                .map_err(|_| bad())?,
        );
        let invite: Self = serde_json::from_slice(&raw).map_err(|_| bad())?;
        ensure!(invite.wrap.is_some(), "首台设备只能在本机创建");
        Ok(invite)
    }
    fn encode(&self) -> Result<Zeroizing<String>> {
        let mut s = Zeroizing::new(String::from("rift2."));
        B64.encode_string(&*Zeroizing::new(serde_json::to_vec(self)?), &mut s);
        Ok(s)
    }
}

fn create_client(id: &str, issuer: &str) -> Result<ReignClient> {
    ensure!(
        CLIENTS.contains(&id) && issuer.len() <= 512,
        "不支持的客户端或入口"
    );
    ReignClient::new(issuer, id).map_err(|_| anyhow!("请输入有效的本机 Reign 入口或 HTTPS 地址"))
}
fn renew_at(tokens: &Tokens) -> Result<Instant> {
    let expiry = tokens.expires_in().context("缺少 Reign 授权有效期")?;
    ensure!(
        expiry > Duration::from_secs(30)
            && expiry <= Duration::from_secs(900)
            && tokens.refresh_token().is_some(),
        "Reign 授权不完整"
    );
    Ok(Instant::now() + expiry.saturating_sub(Duration::from_secs(60)))
}

impl Account {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn issuer(&self) -> &str {
        &self.issuer
    }
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.server)
    }
    pub fn initialized(&self) -> bool {
        self.initialized.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn slot(&self) -> String {
        format!("device-{}-{}", self.namespace, self.fingerprint())
    }

    /// The callback only receives the system-browser URL and, for the optional
    /// device flow, the user code. No authorization tokens go to the UI.
    pub async fn login(
        id: &'static str,
        origin: &str,
        vault: Arc<dyn Vault>,
        device_code: bool,
        show: impl FnOnce(&str, Option<&str>) -> Result<()>,
    ) -> Result<Self> {
        let issuer = origin.trim().trim_end_matches('/');
        let client = create_client(id, issuer)?;
        client
            .route_config()
            .await
            .map_err(|_| anyhow!("未连接到 Reign，请检查本机入口或服务地址"))?;
        let tokens = if device_code {
            let mut printed = Ok(());
            let issued = client
                .device_login(SCOPES, |url, code| printed = show(url, Some(code)))
                .await?;
            printed?;
            issued
        } else {
            client.browser_login(SCOPES, |url| show(url, None)).await?
        };
        Self::authorized(id, issuer, vault, client, tokens, None).await
    }
    pub async fn restore(id: &'static str, vault: Arc<dyn Vault>) -> Result<Option<Self>> {
        let Some(encoded) = vault.read(LOGIN)? else {
            return Ok(None);
        };
        let saved: Saved =
            serde_json::from_str(&encoded).map_err(|_| anyhow!("无法恢复授权，请重新登录"))?;
        ensure!(saved.client == id, MISMATCH);
        let client = create_client(id, &saved.issuer)?;
        client
            .route_config()
            .await
            .map_err(|_| anyhow!("本机 Reign 入口不可用，请稍后重新连接"))?;
        vault.write(LOGIN, None)?;
        let tokens = client
            .refresh(&saved.refresh)
            .await
            .map_err(|_| anyhow!("授权已过期，请重新登录"))?;
        Self::authorized(id, &saved.issuer, vault, client, tokens, Some(&saved))
            .await
            .map(Some)
    }
    async fn authorized(
        id: &'static str,
        issuer: &str,
        vault: Arc<dyn Vault>,
        client: ReignClient,
        tokens: Tokens,
        previous: Option<&Saved>,
    ) -> Result<Self> {
        let checked = async {
            let renew = renew_at(&tokens)?;
            let connection = route::connect(&client, &tokens).await?;
            let (name, ns, space) = connection.discover(issuer).await?;
            if let Some(old) = previous {
                ensure!(old.namespace == ns && old.server == space.server, MISMATCH);
            }
            Self::save_grant(&*vault, &tokens, id, issuer, &ns, space.server)?;
            Ok::<_, anyhow::Error>((name, ns, space, renew))
        }
        .await;
        let (name, ns, space, renew) = match checked {
            Ok(v) => v,
            Err(e) => {
                let _ = client.revoke(&tokens).await;
                return Err(e);
            }
        };
        Ok(Self {
            client_id: id,
            issuer: issuer.into(),
            name,
            namespace: ns,
            server: space.server,
            initialized: space.initialized.into(),
            client,
            vault,
            auth: Mutex::new(Some(Grant { tokens, renew })),
        })
    }
    fn save_grant(
        vault: &dyn Vault,
        tokens: &Tokens,
        id: &str,
        issuer: &str,
        ns: &str,
        server: Key,
    ) -> Result<()> {
        let record = Saved {
            client: id.into(),
            issuer: issuer.into(),
            namespace: ns.into(),
            server,
            refresh: tokens
                .refresh_token()
                .context("未授权刷新")?
                .secret()
                .to_owned(),
        };
        let encoded = Zeroizing::new(serde_json::to_string(&record)?);
        vault.write(LOGIN, Some(&encoded))
    }
    pub async fn logout(&self) -> Result<()> {
        let mut guard = self.auth.lock().await;
        let tokens = guard.take();
        let cleared = self.vault.write(LOGIN, None);
        let revoked = if let Some(grant) = tokens {
            self.client
                .revoke(&grant.tokens)
                .await
                .map_err(|_| anyhow!("本机已退出，服务端撤销未确认，请到 Reign 核对"))
        } else {
            Ok(())
        };
        cleared.and(revoked)
    }
    async fn session(
        &self,
    ) -> Result<(
        tokio::sync::MutexGuard<'_, Option<Grant>>,
        route::Connection,
    )> {
        let mut guard = self.auth.lock().await;
        if guard.as_ref().is_some_and(|v| v.renew <= Instant::now()) {
            let old = guard.take().context("请先登录")?;
            self.vault.write(LOGIN, None)?;
            let token = old
                .tokens
                .refresh_token()
                .context("授权已过期，请重新登录")?;
            let fresh = self
                .client
                .refresh(token.secret())
                .await
                .map_err(|_| anyhow!("未能刷新授权，请重新登录"))?;
            let renew = renew_at(&fresh)?;
            let conn = route::connect(&self.client, &fresh).await?;
            let (_, ns, space) = conn.discover(&self.issuer).await?;
            ensure!(
                ns == self.namespace && self.server == space.server,
                MISMATCH
            );
            Self::save_grant(
                &*self.vault,
                &fresh,
                self.client_id,
                &self.issuer,
                &ns,
                self.server,
            )?;
            *guard = Some(Grant {
                tokens: fresh,
                renew,
            });
            return Ok((guard, conn));
        }
        let conn = route::connect(
            &self.client,
            &guard.as_ref().context("请重新登录 Reign")?.tokens,
        )
        .await?;
        Ok((guard, conn))
    }

    fn device(&self) -> Result<Option<Device>> {
        self.vault
            .read(&self.slot())?
            .map(|v| serde_json::from_str(&v).map_err(|_| anyhow!("无法读取同步设备密钥")))
            .transpose()
    }
    fn save_device(&self, device: &Device) -> Result<()> {
        let encoded = Zeroizing::new(serde_json::to_string(device)?);
        self.vault.write(&self.slot(), Some(&encoded))
    }
    fn member(&self) -> Result<Device> {
        self.device()?.context(NO_DEVICE)
    }
    pub fn paired(&self) -> Result<bool> {
        self.device().map(|x| x.is_some())
    }
    fn context(&self, purpose: &str) -> String {
        format!("rift/2/{}/{}/{purpose}", self.namespace, self.fingerprint())
    }
    fn name_context(&self, key: Key) -> String {
        self.context(&format!("device/{}", B64.encode(key)))
    }

    pub async fn pair(&self, name: &str, invite: Option<&str>) -> Result<Directory> {
        let name = name.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 48 && !name.chars().any(char::is_control),
            "设备名称需要 1 到 48 个字符"
        );
        let (_guard, conn) = self.session().await?;
        let first = invite.is_none();
        let ticket = if let Some(code) = invite {
            let t = Invitation::decode(code)?;
            ensure!(
                t.namespace == self.namespace && t.server == self.server,
                "配对码属于其他账号或空间"
            );
            t
        } else {
            Invitation {
                namespace: self.namespace.clone(),
                server: self.server,
                temporary: Identity::generate()?,
                wrap: None,
            }
        };
        if let Some(existing) = self.device()? {
            // A timeout or a revoked OAuth grant cannot prove a lost device.
            // Preserve an enrolled owner even if the service has been reset.
            ensure!(!existing.owner || existing.pending, "本机已经是主设备");
            match conn.bind(self, &existing.identity).await {
                Ok(_) => bail!("本机已经加入该同步空间"),
                Err(err) if device_rejected(&err) => {
                    if existing.owner {
                        let status: Space = conn
                            .transport("space.describe", serde_json::json!({}))
                            .await?;
                        ensure!(
                            first && status.server == self.server && !status.initialized,
                            MISMATCH
                        );
                    }
                }
                Err(err) => return Err(err),
            }
        }
        if first {
            let _: serde_json::Value = conn
                .transport(
                    "bootstrap.create",
                    BootstrapRequest {
                        server: self.server,
                        temporary: ticket.temporary.public,
                    },
                )
                .await?;
        }
        let mut link = conn.bind(self, &ticket.temporary).await?;
        let Reply::Invitation { capsule } = conn.call(&mut link, Request::Pairing).await? else {
            bail!("配对请求未确认")
        };
        let group = match (&ticket.wrap, capsule) {
            (Some(wrap), Some(blob)) => open(wrap, &ticket.context(), &blob)?,
            (None, None) if first => random_key()?,
            _ => bail!("邀请与空间不匹配"),
        };
        let device = Device {
            identity: Identity::generate()?,
            owner: first,
            pending: true,
            group,
        };
        let public = device.identity.public;
        let name = seal(&device.group, &self.name_context(public), &name)?;
        // Stage in the OS vault before the one-time invite is consumed. If
        // the reply is lost, the device can still prove its identity later.
        self.save_device(&device)?;
        let enrolled = conn.call(&mut link, Request::Enroll { public, name }).await;
        if !matches!(enrolled, Ok(Reply::Done)) && conn.bind(self, &device.identity).await.is_err()
        {
            bail!("配对结果待确认，请重新连接后刷新设备")
        }
        self.directory_on(&conn, device).await
    }
    pub async fn directory(&self) -> Result<Directory> {
        let (_guard, conn) = self.session().await?;
        self.directory_on(&conn, self.member()?).await
    }
    async fn directory_on(
        &self,
        conn: &route::Connection,
        mut device: Device,
    ) -> Result<Directory> {
        let mut link = conn.bind(self, &device.identity).await?;
        let Reply::Members { devices, revision } = conn.call(&mut link, Request::Directory).await?
        else {
            bail!("无法确认设备列表")
        };
        let mut peers = Vec::new();
        let mut seen = false;
        for m in devices {
            let this = m.public == device.identity.public;
            if this {
                ensure!(device.owner == m.owner, MISMATCH);
                seen = true;
            }
            let name: String = open(&device.group, &self.name_context(m.public), &m.name)?;
            ensure!(
                name.chars().count() <= 48 && !name.chars().any(char::is_control),
                "设备名称异常"
            );
            peers.push(Peer {
                id: m.public,
                name,
                owner: m.owner,
                this_device: this,
            });
        }
        ensure!(seen && peers.len() <= MAX_DEVICES, "当前设备不在此空间");
        if device.pending {
            device.pending = false;
            self.save_device(&device)?;
        }
        self.initialized
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(Directory {
            devices: peers,
            revision,
        })
    }
    pub async fn invite(&self) -> Result<Zeroizing<String>> {
        let (_guard, conn) = self.session().await?;
        let device = self.member()?;
        ensure!(device.owner, "请在主设备上生成配对码");
        let mut link = conn.bind(self, &device.identity).await?;
        let ticket = Invitation {
            namespace: self.namespace.clone(),
            server: self.server,
            temporary: Identity::generate()?,
            wrap: Some(random_key()?),
        };
        let capsule = seal(
            ticket.wrap.as_ref().unwrap(),
            &ticket.context(),
            &device.group,
        )?;
        let request = Request::Invite {
            temporary: ticket.temporary.public,
            capsule,
        };
        ensure!(
            matches!(conn.call(&mut link, request).await?, Reply::Done),
            "未确认邀请"
        );
        ticket.encode()
    }
    pub async fn remove(&self, id: Key) -> Result<Directory> {
        let (_guard, conn) = self.session().await?;
        let device = self.member()?;
        ensure!(
            device.owner && id != device.identity.public,
            "只能由主设备移除其他设备"
        );
        let mut link = conn.bind(self, &device.identity).await?;
        ensure!(
            matches!(
                conn.call(&mut link, Request::Remove { public: id }).await?,
                Reply::Done
            ),
            "未确认移除"
        );
        self.directory_on(&conn, device).await
    }
    pub async fn leave(&self) -> Result<()> {
        let (_guard, conn) = self.session().await?;
        let device = self.member()?;
        ensure!(!device.owner, "主设备不能自行离开");
        let mut link = conn.bind(self, &device.identity).await?;
        ensure!(
            matches!(conn.call(&mut link, Request::Leave).await?, Reply::Done),
            "未确认移除"
        );
        self.vault.write(&self.slot(), None)
    }
    /// Read-only snapshots never send a write, including when the server
    /// returns a noncanonical document that would be normalized by merge.
    pub async fn pull(&self) -> Result<(ProfileStore, u64)> {
        let empty = ProfileStore::new_in_memory();
        let SyncResult::Applied {
            library,
            revision,
            uploaded: false,
            ..
        } = self.merge(&empty, None, false).await?
        else {
            bail!("无法读取连接库快照")
        };
        Ok((library, revision))
    }

    pub async fn sync(
        &self,
        store: &ProfileStore,
        resolution: Option<(Review, Prefer)>,
    ) -> Result<SyncResult> {
        self.merge(store, resolution, true).await
    }
    async fn merge(
        &self,
        store: &ProfileStore,
        resolution: Option<(Review, Prefer)>,
        writable: bool,
    ) -> Result<SyncResult> {
        let (_guard, conn) = self.session().await?;
        let device = self.member()?;
        let mut link = conn.bind(self, &device.identity).await?;
        let Reply::Document { revision, envelope } = conn.call(&mut link, Request::Get).await?
        else {
            bail!("未取得云端连接库")
        };
        let id = self.index_id(&device);
        let (result, upload) = rift_library::prepare(
            store,
            id,
            &device.group,
            |rev| self.context(&format!("library/{rev}")),
            revision,
            envelope,
            resolution,
        )?;
        if let Some(envelope) = upload {
            ensure!(writable, "云端连接库需要先在桌面端确认");
            match conn
                .call(
                    &mut link,
                    Request::Put {
                        base: revision,
                        envelope,
                    },
                )
                .await?
            {
                Reply::Saved { revision: v } if v == revision + 1 => {}
                _ => bail!("云端未确认同步，请先刷新"),
            }
        }
        Ok(result)
    }
    fn index_id(&self, device: &Device) -> String {
        format!(
            "reign/{}/{}",
            self.namespace,
            fingerprint(&device.identity.public)
        )
    }
}

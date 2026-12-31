//! Reign v3. A certificate probe cannot collect credentials. A password is
//! accepted only by a single-use, pinned login with a visible consent form.
use super::*;
use reign_client::{NativeLogin, PairingCandidate};

const BASIC: &[&str] = &["profile", "offline_access"];
const LIBRARY: &[&str] = &[
    "profile",
    "offline_access",
    "rift:connect",
    "rift:sync",
    "rift:manage",
];

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct Saved {
    client: String,
    root: String,
    #[serde(default)]
    address: Option<String>,
    issuer: String,
    subject: String,
    namespace: String,
    server: Option<Key>,
    refresh: String,
}

enum Expected<'a> {
    Login {
        issuer: &'a str,
        upgrade: Option<&'a Account>,
    },
    Restore(&'a Saved),
}
impl Expected<'_> {
    fn check_profile(&self, profile: &reign_client::Profile, client: &NativeClient) -> Result<()> {
        match self {
            Self::Login { issuer, upgrade } => {
                ensure!(profile.issuer == *issuer, MISMATCH);
                if let Some(old) = upgrade {
                    ensure!(
                        old.subject == profile.sub
                            && old.issuer == *issuer
                            && old.trusted_fingerprint() == client.server().fingerprint(),
                        "请使用当前账号授权同步"
                    );
                }
            }
            Self::Restore(old) => ensure!(
                profile.issuer == old.issuer && profile.sub == old.subject,
                MISMATCH
            ),
        }
        Ok(())
    }
}

pub enum Login {
    Link(Box<LinkPreview>),
    Verify(Verification),
    Consent(Box<Authorization>),
}
pub struct Verification {
    id: &'static str,
    candidate: PairingCandidate,
    recheck: bool,
    vault: Arc<dyn Vault>,
    sync: bool,
}
pub struct Authorization {
    id: &'static str,
    client: NativeClient,
    login: NativeLogin,
    deadline: Instant,
    vault: Arc<dyn Vault>,
    sync: bool,
    upgrade: Option<Arc<Account>>,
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
impl Verification {
    pub fn fingerprint(&self) -> String {
        self.candidate.fingerprint()
    }
    pub async fn verify(self, expected: &str) -> Result<Login> {
        let expected = expected.trim();
        ensure!(
            expected.len() == 64 && expected.bytes().all(|c| c.is_ascii_hexdigit()),
            "请输入管理员提供的 64 位 SHA-256 指纹"
        );
        // The only source of expected is the user's independent pin field.
        let server = self.candidate.verify(expected)?;
        let client = links::native(server, self.id)?;
        Authorization::direct(self.id, client, self.vault, self.sync, self.recheck).await
    }
}
impl Login {
    pub async fn start(
        id: &'static str,
        address: &str,
        vault: Arc<dyn Vault>,
        sync: bool,
        recheck: bool,
    ) -> Result<Self> {
        let address = address.trim();
        ensure!(CLIENTS.contains(&id), "不支持的 Reign 客户端");
        if address.contains('#') {
            ensure!(!recheck, "重新核对指纹时请只填写服务器地址");
            return Self::preview(id, address, vault, sync);
        }
        let address = links::target(address)?;
        if recheck {
            ensure!(Self::can_recheck(&address), "请使用新的设备专属码更新入口");
        } else if let Some(client) = links::stored(id, &*vault, &address).await? {
            let step = Authorization::begin(id, client, vault.clone(), sync, None).await?;
            links::select(&*vault, &address)?;
            return Ok(step);
        }
        let candidate = NativeClient::discover(&address)
            .await
            .map_err(|_| anyhow!("无法读取服务器指纹，请检查 Route 地址和 TCP 端口"))?;
        Ok(Self::Verify(Verification {
            id,
            candidate,
            vault,
            sync,
            recheck,
        }))
    }
    pub async fn enable_sync(account: Arc<Account>) -> Result<Self> {
        ensure!(!account.sync_enabled(), "连接库同步已授权");
        Authorization::begin(
            account.client_id,
            account.client.clone(),
            account.vault.clone(),
            true,
            Some(account),
        )
        .await
    }
    pub async fn cancel(self) {
        if let Self::Consent(request) = self {
            let _ = tokio::time::timeout(Duration::from_secs(4), request.login.cancel()).await;
        }
    }
}

impl Authorization {
    pub(super) async fn direct(
        id: &'static str,
        client: NativeClient,
        vault: Arc<dyn Vault>,
        sync: bool,
        recheck: bool,
    ) -> Result<Login> {
        let step = Self::begin(id, client.clone(), vault.clone(), sync, None).await?;
        if let Err(e) = links::remember_direct(&*vault, client.server(), recheck).await {
            step.cancel().await;
            return Err(e);
        }
        Ok(step)
    }
    pub(super) async fn begin(
        id: &'static str,
        client: NativeClient,
        vault: Arc<dyn Vault>,
        sync: bool,
        upgrade: Option<Arc<Account>>,
    ) -> Result<Login> {
        let scopes = if sync { LIBRARY } else { BASIC };
        let started = Instant::now();
        let login = client
            .begin(scopes)
            .await
            .map_err(|_| anyhow!("无法取得授权，请核对服务指纹并确认 Reign 已安装 Rift v3 服务"))?;
        ensure!(
            !login.consent.issuer.is_empty()
                && !login.consent.name.trim().is_empty()
                && login
                    .consent
                    .permissions
                    .iter()
                    .all(|p| !p.label.trim().is_empty()),
            "Reign 授权信息无效"
        );
        let deadline = started + Duration::from_secs(u64::from(login.consent.expires_in.min(120)));
        ensure!(deadline > Instant::now(), "授权请求已超时，请重新连接");
        Ok(Login::Consent(Box::new(Self {
            deadline,
            id,
            client,
            login,
            vault,
            sync,
            upgrade,
        })))
    }
    pub fn remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }
    pub fn app_name(&self) -> &str {
        &self.login.consent.name
    }
    pub fn permissions(&self) -> impl Iterator<Item = (&str, &str)> {
        self.login
            .consent
            .permissions
            .iter()
            .map(|p| (p.id.as_str(), p.label.as_str()))
    }
    pub fn address(&self) -> &str {
        self.client.server().address()
    }
    pub fn fingerprint(&self) -> &str {
        self.client.server().fingerprint()
    }
    pub async fn approve(self, username: &str, password: Zeroizing<String>) -> Result<Account> {
        ensure!(!self.remaining().is_zero(), "授权请求已超时，请重新连接");
        let username = username.trim();
        ensure!(
            !username.is_empty() && !password.is_empty(),
            "请填写账号和密码"
        );
        let mut password = password;
        let issuer = self.login.consent.issuer.clone();
        let tokens = self
            .login
            .approve(username, std::mem::take(&mut *password))
            .await
            .map_err(|_| anyhow!("登录未通过或授权已过期，请重新登录"))?;
        let account = Account::authorized(
            self.id,
            self.client,
            self.vault,
            tokens,
            self.sync,
            Expected::Login {
                issuer: &issuer,
                upgrade: self.upgrade.as_deref(),
            },
        )
        .await?;
        if let Some(old) = self.upgrade {
            // The new grant is committed. Never clear its credential when
            // revoking the narrower, superseded profile-only authorization.
            if let Some(grant) = old.auth.lock().await.take() {
                let _ = old.client.revoke(&grant.tokens).await;
            }
        }
        Ok(account)
    }
}

// The pinned SDK returns ConnectError while establishing the channel. Once
// login.refresh could have reached the server, errors are operation Codes
// instead. Never reuse a grant for those ambiguous post-send failures.
pub fn channel_unavailable(error: &anyhow::Error) -> bool {
    use reign_client::route::ConnectError;
    matches!(
        error.downcast_ref::<ConnectError>(),
        Some(ConnectError::Network | ConnectError::Timeout)
    )
}

impl Saved {
    fn store(&self, vault: &dyn Vault) -> Result<()> {
        let encoded = Zeroizing::new(serde_json::to_string(self)?);
        vault.write(LOGIN, Some(&encoded))
    }
    fn decode(raw: &str) -> Result<Self> {
        serde_json::from_str(raw).map_err(|_| anyhow!("无法恢复授权，请重新登录"))
    }
    fn matches(&self, client: &NativeClient, id: &str) -> bool {
        self.client == id
            && self.root == client.server().fingerprint()
            && self
                .address
                .as_deref()
                .is_none_or(|address| address == client.server().address())
    }
    // A locked device record must not turn a recoverable storage error
    // into a logout after rotation. Check the same slots as adopt_v2_device.
    fn check_access(&self, vault: &dyn Vault) -> Result<()> {
        if let Some(key) = &self.server {
            let server = fingerprint(key);
            let slot = Account::device_slot(&self.client, &self.root, &self.namespace, &server);
            if vault.read(&slot)?.is_none() {
                let legacy = Account::legacy_slot(&self.namespace, &server);
                if vault.read(&format!("adopted-{legacy}"))?.is_none() {
                    vault.read(&legacy)?;
                }
            }
        }
        Ok(())
    }
    async fn rotate(
        &mut self,
        client: &NativeClient,
        vault: &dyn Vault,
        grant: &mut Option<Grant>,
    ) -> Result<Grant> {
        // A local refusal to clear the token must leave the session usable.
        // Consume once before going on the wire. If the response is lost
        // neither a restart nor a second action can replay the old secret.
        vault.write(LOGIN, None)?;
        let old = grant.take();
        let tokens = match client.refresh(&self.refresh).await {
            Ok(tokens) => tokens,
            Err(e) if channel_unavailable(&e) => {
                ensure!(vault.read(LOGIN)?.is_none(), MISMATCH);
                self.store(vault)?;
                *grant = old;
                return Err(e.context("暂时无法连接 Reign，已保留登录状态"));
            }
            Err(_) => bail!("无法确认刷新结果，请重新登录"),
        };
        self.refresh.zeroize();
        let renew = renew_at(&tokens)?;
        self.refresh = tokens
            .refresh_token()
            .context("请重新登录")?
            .secret()
            .to_owned();
        if let Err(error) = self.store(vault) {
            let _ = client.revoke(&tokens).await;
            return Err(error);
        }
        Ok(Grant { tokens, renew })
    }
}

impl Account {
    pub async fn restore(id: &'static str, vault: Arc<dyn Vault>) -> Result<Option<Self>> {
        // Never send a legacy Portal refresh token over a new connection.
        let Some(raw) = vault.read(LOGIN)? else {
            return Ok(None);
        };
        let mut previous = Saved::decode(&raw)?;
        let client = links::restore(id, &*vault, previous.address.as_deref()).await?;
        ensure!(previous.matches(&client, id), MISMATCH);
        previous.check_access(&*vault)?;
        let fresh = previous.rotate(&client, &*vault, &mut None).await?;
        let result = Self::authorized(
            id,
            client,
            vault.clone(),
            fresh.tokens,
            previous.server.is_some(),
            Expected::Restore(&previous),
        )
        .await;
        match result {
            Ok(account) => Ok(Some(account)),
            Err(e) => {
                vault.write(LOGIN, None)?;
                Err(e)
            }
        }
    }
    async fn authorized(
        id: &'static str,
        client: NativeClient,
        vault: Arc<dyn Vault>,
        tokens: Tokens,
        sync: bool,
        expected: Expected<'_>,
    ) -> Result<Self> {
        let checked = async {
            let renew = renew_at(&tokens)?;
            let conn = route::connect(&client, &tokens).await?;
            let profile = conn.profile().await?;
            expected.check_profile(&profile, &client)?;
            let (namespace, server, initialized) = if sync {
                let (ns, space) = conn.discover(&profile).await?;
                (ns, Some(space.server), space.initialized)
            } else {
                (String::new(), None, false)
            };
            if let Expected::Restore(old) = expected {
                ensure!(old.namespace == namespace && old.server == server, MISMATCH);
            }
            let name = if profile.display_name.is_empty() {
                profile.username
            } else {
                profile.display_name
            };
            let name = name
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect::<String>();
            let saved = Saved {
                client: id.into(),
                root: client.server().fingerprint().to_owned(),
                address: Some(client.server().address().into()),
                issuer: profile.issuer,
                subject: profile.sub,
                namespace,
                server,
                refresh: tokens
                    .refresh_token()
                    .context("授权未提供刷新令牌")?
                    .secret()
                    .to_owned(),
            };
            Ok::<_, anyhow::Error>((saved, name, initialized, renew, conn))
        }
        .await;
        let (record, name, initialized, renew, conn) = match checked {
            Ok(data) => data,
            Err(err) => {
                let _ = client.revoke(&tokens).await;
                return Err(err);
            }
        };
        let account = Self {
            client_id: id,
            issuer: record.issuer.clone(),
            subject: record.subject.clone(),
            name,
            namespace: record.namespace.clone(),
            server: record.server,
            initialized: initialized.into(),
            client,
            vault,
            auth: Mutex::new(Some(Grant { tokens, renew })),
        };
        let setup = async {
            if account.sync_enabled() && initialized {
                account.adopt_v2_device(&conn).await?;
            }
            // A restored, rotated grant is already committed.
            if matches!(expected, Expected::Login { .. }) {
                record.store(&*account.vault)?;
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(e) = setup {
            if let Some(grant) = account.auth.lock().await.take() {
                let _ = account.client.revoke(&grant.tokens).await;
            }
            return Err(e);
        }
        Ok(account)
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
            Err(anyhow!("本机已退出，服务端撤销未确认，请到 Reign 核对"))
        };
        cleared.and(revoked)
    }

    pub(super) async fn session(
        &self,
    ) -> Result<(
        tokio::sync::MutexGuard<'_, Option<Grant>>,
        route::Connection,
    )> {
        self.service_key()?;
        let mut guard = self.auth.lock().await;
        if guard.as_ref().is_some_and(|v| v.renew <= Instant::now()) {
            let old = guard.as_ref().context("请重新登录")?;
            let raw = self.vault.read(LOGIN)?.context("请重新登录")?;
            let mut saved = Saved::decode(&raw)?;
            ensure!(
                saved.matches(&self.client, self.client_id)
                    && saved.issuer == self.issuer
                    && saved.subject == self.subject
                    && saved.namespace == self.namespace
                    && saved.server == self.server
                    && old
                        .tokens
                        .refresh_token()
                        .is_some_and(|t| t.secret() == &saved.refresh),
                MISMATCH
            );
            *guard = Some(saved.rotate(&self.client, &*self.vault, &mut guard).await?);
        }
        // Connections are per operation. Rotation has committed before we
        // open a new channel. No in-flight write is ever replayed.
        let conn = route::connect(
            &self.client,
            &guard.as_ref().context("请重新登录 Reign")?.tokens,
        )
        .await?;
        Ok((guard, conn))
    }
}

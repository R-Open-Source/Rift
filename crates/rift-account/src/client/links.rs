//! The SDK owns the link grammar, certificate probe and Route address book.
//! A preview is inert. Only an explicit confirmation can redeem the link.
use super::*;
use reign_client::{
    ConnectionLink, DeviceLink, TrustedServer,
    route::address::{AddressKind, VersionMark, generate_device_key, parse_address},
};
use sha2::{Digest, Sha256};

const LEGACY: &str = "trust-route-v3";
const LAST: &str = "route-target-v1";
pub const ROUTE_DEVICE_SLOT: &str = "route-device-v1";
const BAD_LINK: &str = "无效的 Reign 连接码，请粘贴或扫描管理员提供的完整链接";
const NEED_KEY: &str = "请先打开「设备公钥」，把本机公钥交给管理员签发专属码";
const BAD_KEY: &str = "无法读取本机 Route 设备密钥，请检查系统凭据库";
const BAD_RECORD: &str = "无法恢复已保存的 Reign 入口，请核对服务器配置";
const WRONG_ROOT: &str = "链接与已信任的服务器指纹不同，请用裸地址独立核对指纹";
const UNVERIFIED: &str = "专属码验证失败，请确认签发设备、有效期和版本";
static IMPORT: Mutex<()> = Mutex::const_new(());

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    file: String,
    pin: String,
    mark: VersionMark,
    // A future directory binding must never be overwritten by an offline QR.
    directory: bool,
}

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
struct LocalKey {
    public: Key,
    secret: Key,
    #[zeroize(skip)]
    pairing: Option<Checkpoint>,
}

impl LocalKey {
    fn load(vault: &dyn Vault) -> Result<Option<Self>> {
        let Some(s) = vault.read(ROUTE_DEVICE_SLOT)? else {
            return Ok(None);
        };
        let key: Self = serde_json::from_str(&s).map_err(|_| anyhow!(BAD_KEY))?;
        ensure!(key.secret != [0; 32] && key.public != [0; 32], BAD_KEY);
        Ok(Some(key))
    }

    fn store(&self, vault: &dyn Vault) -> Result<()> {
        // One protected item is the commit point for the device, original
        // opaque pairing file, pairing pin and highest accepted version.
        let value = Zeroizing::new(serde_json::to_string(self)?);
        vault.write(ROUTE_DEVICE_SLOT, Some(&value))?;
        ensure!(
            vault.read(ROUTE_DEVICE_SLOT)?.as_deref() == Some(&*value),
            "未能保存设备配置，已停止登录"
        );
        Ok(())
    }

    fn previous(&self) -> Result<Option<(&str, &VersionMark)>> {
        let Some(p) = self.pairing.as_ref() else {
            return Ok(None);
        };
        ensure!(!p.directory, "此设备已使用在线目录，不能改用离线专属码");
        Ok(Some((&p.pin, &p.mark)))
    }

    async fn import(
        &mut self,
        link: &DeviceLink,
        id: &str,
        vault: &dyn Vault,
    ) -> Result<NativeClient> {
        let previous = self.previous()?;
        if let Some((pin, mark)) = previous {
            ensure!(
                pin == link.fingerprint() && mark.id == link.id(),
                "此设备已绑定其他入口，不能替换入口或签发身份"
            );
        }
        let (client, mark) = NativeClient::from_device_link(link, &self.secret, previous, id)
            .await
            .map_err(|_| anyhow!(UNVERIFIED))?;
        ensure!(mark.id == link.id() && mark.digest.is_some(), UNVERIFIED);
        if let Some((_, old)) = previous {
            ensure!(
                mark.version > old.version || *old == mark,
                "专属码版本过旧或存在冲突"
            );
        }
        self.pairing = Some(Checkpoint {
            file: link.pairing_file(),
            pin: link.fingerprint().to_owned(),
            mark,
            directory: false,
        });
        self.store(vault)?;
        Ok(client)
    }

    async fn restore(&self, target: &str, id: &str) -> Result<NativeClient> {
        let (pin, previous) = self.previous()?.context(BAD_RECORD)?;
        let pairing = self.pairing.as_ref().context(BAD_RECORD)?;
        let (client, mark) = NativeClient::paired(
            pairing.file.as_bytes(),
            pin,
            &self.secret,
            Some(previous),
            id,
            Some(target),
        )
        .await
        .map_err(|_| anyhow!("无法恢复设备专属入口，配置可能已过期，请重新获取专属码"))?;
        ensure!(
            &mark == previous
                && client.server().address() == target
                && client.online_directory().is_none(),
            BAD_RECORD
        );
        Ok(client)
    }
}

/// A formatted public key is the only key material exposed to the user.
impl Account {
    pub async fn route_public_key(vault: &dyn Vault) -> Result<String> {
        let _local = IMPORT.lock().await;
        let _file = vault.lock_route()?;
        let key = match LocalKey::load(vault)? {
            Some(existing) => existing,
            None => {
                let generated = generate_device_key()
                    .await
                    .map_err(|_| anyhow!("无法生成 Route 设备密钥"))?;
                let new = LocalKey {
                    public: generated.public,
                    secret: generated.secret.as_slice().try_into().context(BAD_KEY)?,
                    pairing: None,
                };
                new.store(vault)?;
                new
            }
        };
        Ok(reign_client::device_public_key(&key.public))
    }
    pub fn last_address(vault: &dyn Vault) -> Result<Option<String>> {
        if let Some(v) = vault.read(LAST)? {
            return Ok(Some(target(&v)?));
        }
        legacy(vault)?.map(|s| direct(s.address())).transpose()
    }
}

fn legacy(vault: &dyn Vault) -> Result<Option<TrustedServer>> {
    vault
        .read(LEGACY)?
        .map(|v| serde_json::from_str(&v).map_err(|_| anyhow!(BAD_RECORD)))
        .transpose()
}
fn direct(address: &str) -> Result<String> {
    reign_link::direct_address(address).map_err(|_| anyhow!("请输入 Route 直连地址或完整链接"))
}

fn slot(canonical: &str) -> String {
    format!("route-direct-v1-{:x}", Sha256::digest(canonical))
}
fn previous(vault: &dyn Vault, address: &str) -> Result<Option<TrustedServer>> {
    let canonical = direct(address)?;
    if let Some(raw) = vault.read(&slot(&canonical))? {
        let server: TrustedServer = serde_json::from_str(&raw).map_err(|_| anyhow!(BAD_RECORD))?;
        ensure!(direct(server.address())? == canonical, BAD_RECORD);
        return Ok(Some(server));
    }
    if let Some(old) = legacy(vault)?
        && direct(old.address())? == canonical
    {
        return Ok(Some(
            old.with_address(&canonical)
                .map_err(|_| anyhow!(BAD_RECORD))?,
        ));
    }
    Ok(None)
}
pub(super) fn target(text: &str) -> Result<String> {
    ensure!(
        text.starts_with("route://") && text.len() <= 512 && !text.contains(['#', '?']),
        "请输入 Route 直连地址或完整链接"
    );
    match parse_address(text) {
        Ok(AddressKind::Direct { .. }) => direct(text),
        Ok(AddressKind::Id { .. }) => Ok(text.to_owned()),
        _ => bail!("请输入 Route 直连地址或完整链接"),
    }
}
pub(super) fn configure(client: NativeClient) -> NativeClient {
    #[cfg(test)]
    let client = client.tcp_only(std::env::var_os("RIFT_TEST_TCP").is_some());
    client
}
pub(super) fn native(server: TrustedServer, id: &str) -> Result<NativeClient> {
    ensure!(CLIENTS.contains(&id), "不支持的 Reign 客户端");
    NativeClient::new(server, id)
        .map(configure)
        .map_err(|_| anyhow!(BAD_RECORD))
}
pub(super) async fn stored(
    id: &str,
    vault: &dyn Vault,
    address: &str,
) -> Result<Option<NativeClient>> {
    ensure!(CLIENTS.contains(&id), "不支持的 Reign 客户端");
    if matches!(parse_address(address), Ok(AddressKind::Id { .. })) {
        let _local = IMPORT.lock().await;
        let _file = vault.lock_route()?;
        let key = LocalKey::load(vault)?.context(NEED_KEY)?;
        return key.restore(address, id).await.map(configure).map(Some);
    }
    previous(vault, address)?.map(|s| native(s, id)).transpose()
}

pub(super) async fn restore(
    id: &str,
    vault: &dyn Vault,
    address: Option<&str>,
) -> Result<NativeClient> {
    if let Some(address) = address {
        return stored(id, vault, &target(address)?)
            .await?
            .context(BAD_RECORD);
    }
    // Tokens issued before link support can only use their original trust slot.
    native(legacy(vault)?.context(BAD_RECORD)?, id)
}
pub(super) async fn remember_direct(
    vault: &dyn Vault,
    server: &TrustedServer,
    recheck: bool,
) -> Result<()> {
    let _local = IMPORT.lock().await;
    let _file = vault.lock_route()?;
    let address = direct(server.address())?;
    if !recheck && let Some(old) = previous(vault, &address)? {
        ensure!(old.fingerprint() == server.fingerprint(), WRONG_ROOT);
    }
    vault.write(&slot(&address), Some(&serde_json::to_string(server)?))?;
    select(vault, &address)
}
pub(super) fn select(vault: &dyn Vault, address: &str) -> Result<()> {
    vault.write(LAST, Some(address))
}

pub struct LinkPreview {
    link: ConnectionLink,
    id: &'static str,
    vault: Arc<dyn Vault>,
    sync: bool,
    switching: bool,
}
impl LinkPreview {
    pub fn is_device(&self) -> bool {
        matches!(self.link, ConnectionLink::Device(_))
    }
    pub fn destination(&self) -> &str {
        match &self.link {
            ConnectionLink::Direct(l) => l.address(),
            ConnectionLink::Device(l) => l.id(),
        }
    }
    pub fn fingerprint(&self) -> &str {
        match &self.link {
            ConnectionLink::Direct(l) => l.fingerprint(),
            ConnectionLink::Device(l) => l.fingerprint(),
        }
    }
    pub fn switching(&self) -> bool {
        self.switching
    }
    pub async fn confirm(self) -> Result<Login> {
        let Self {
            link,
            id,
            vault,
            sync,
            ..
        } = self;
        let client = match link {
            ConnectionLink::Direct(link) => {
                let old = previous(&*vault, link.address())?;
                if let Some(saved) = &old {
                    ensure!(saved.fingerprint() == link.fingerprint(), WRONG_ROOT);
                }
                let client = NativeClient::from_server_link(&link, id, old.as_ref())
                    .await
                    .map_err(|_| anyhow!("无法验证服务器链接，请检查地址和 SHA-256 指纹"))?;
                return Authorization::direct(id, configure(client), vault, sync, false).await;
            }
            ConnectionLink::Device(link) => {
                let _local = IMPORT.lock().await;
                let _file = vault.lock_route()?;
                let mut device = LocalKey::load(&*vault)?.context(NEED_KEY)?;
                let client = device.import(&link, id, &*vault).await?;
                select(&*vault, client.server().address())?;
                client
            }
        };
        Authorization::begin(id, configure(client), vault, sync, None).await
    }
}
impl Login {
    /// Scanners must use this entry point: no implicit direct-address fallback.
    pub fn preview(
        id: &'static str,
        text: &str,
        vault: Arc<dyn Vault>,
        sync: bool,
    ) -> Result<Self> {
        ensure!(CLIENTS.contains(&id), "不支持的 Reign 客户端");
        let link: ConnectionLink = text.trim().parse().map_err(|_| anyhow!(BAD_LINK))?;
        let prior = Account::last_address(&*vault)?;
        let switching = prior.is_some_and(|address| match &link {
            ConnectionLink::Direct(l) => address != l.address(),
            ConnectionLink::Device(l) => {
                !matches!(parse_address(&address),Ok(AddressKind::Id{id}) if id==l.id())
            }
        });
        Ok(Self::Link(Box::new(LinkPreview {
            link,
            id,
            vault,
            sync,
            switching,
        })))
    }
    pub fn can_recheck(address: &str) -> bool {
        direct(address.trim()).is_ok()
    }
}

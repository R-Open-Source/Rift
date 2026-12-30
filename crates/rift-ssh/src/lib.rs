//! SSH transport shared by native clients. A login owns the transport and any
//! upstream jumps. Each terminal and file channel holds a separate reference.
mod auth;
mod identity;
pub use identity::{certificate_companion, check_user_certificate};
mod forward;
mod host;
mod terminal;
pub use auth::{Challenge, Interaction, LoginChoice, LoginMethods, SecretKind};
pub use host::KnownHosts;
pub use terminal::Terminal;

use rift_core::{ConnectionConfig, SshConfig};
use russh::client;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::{net::TcpStream, runtime::Runtime, time::timeout};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("SSH 连接超时")]
    Timeout,
    #[error("SSH 会话已断开")]
    Closed,
    #[error("已取消 SSH 连接")]
    Cancelled,
    #[error("SSH 主机密钥与已知记录不符，已停止连接")]
    Changed,
    #[error("请核对 SSH 主机指纹 {0}")]
    UnknownHost(String),
    #[error("无法读取 SSH 私钥，请检查路径、权限和密钥格式")]
    Key,
    #[error("SSH 登录失败，请检查用户名和凭据")]
    Authentication,
    #[error("SSH 连接无效，{0}")]
    Invalid(String),
    #[error("SSH 连接失败，{0}")]
    Io(#[from] std::io::Error),
    #[error("SSH 通道错误，{0}")]
    Protocol(#[from] russh::Error),
}
pub type Result<T> = std::result::Result<T, Error>;
/// Inspect the envelope with the login codec, without trying passphrases.
pub fn requires_passphrase(raw: &str) -> Result<bool> {
    match auth::unprotected_key(raw) {
        Ok(_) => Ok(false),
        Err(russh::keys::Error::KeyIsEncrypted) => Ok(true),
        Err(_) => Err(Error::Key),
    }
}

/// Parse an unencrypted private key using the exact native login codec.
pub fn public_key_from_identity(raw: &str) -> Result<String> {
    auth::unprotected_key(raw)
        .map_err(|_| Error::Key)?
        .public_key()
        .to_openssh()
        .map_err(|_| Error::Key)
}

/// Validate an imported key with the same parser as SSH authentication.
/// Return only a one-line public key, never the decrypted private key.
pub fn import_public_key(raw: &str, passphrase: &str) -> std::result::Result<String, &'static str> {
    let key = match auth::unprotected_key(raw) {
        Ok(key) if passphrase.is_empty() => key,
        Ok(_) => return Err("此私钥未加密，请将原口令留空"),
        Err(russh::keys::Error::KeyIsEncrypted) if passphrase.is_empty() => {
            return Err("这是加密私钥，请输入原口令");
        }
        Err(russh::keys::Error::KeyIsEncrypted) => {
            russh::keys::decode_secret_key(raw, Some(passphrase))
                .map_err(|_| "无法解锁私钥，请检查原口令和私钥内容")?
        }
        Err(_) => return Err("无法识别此私钥，请检查内容是否完整或格式是否受支持"),
    };
    // A private-key comment may contain newlines or options. Do not carry it
    // over into a .pub file meant to be copied to authorized_keys.
    let mut public = key.public_key().clone();
    public.set_comment("");
    public.to_openssh().map_err(|_| "无法生成配对公钥")
}

pub type Channel = russh::Channel<client::Msg>;
const IO_TIMEOUT: Duration = Duration::from_secs(20);

pub fn runtime() -> Result<&'static Runtime> {
    static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .thread_name("rift-ssh")
                .build()
        })
        .as_ref()
        .map_err(|e| Error::Invalid(e.to_string()))
}

pub struct Login {
    pub config: SshConfig,
    pub known_hosts: KnownHosts,
    /// Only an explicit request on desktop may consult the user's agent/default keys.
    pub use_system_identities: bool,
    pub interaction: Arc<dyn Interaction>,
}

/// In-memory identity of one authenticated SSH transport. Never a filesystem path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LoginId(u64);

/// A non-owning, unforgeable reference to exactly one login. A stale tab or
/// delayed operation cannot reconnect or accidentally address a later login.
#[derive(Clone)]
pub struct SessionRef {
    id: LoginId,
    connection: std::sync::Weak<Connection>,
}
impl PartialEq for SessionRef {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for SessionRef {}
impl std::fmt::Debug for SessionRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.id.fmt(f)
    }
}
impl SessionRef {
    pub fn upgrade(&self) -> Result<Arc<Connection>> {
        self.connection
            .upgrade()
            .filter(|c| c.is_open())
            .ok_or(Error::Closed)
    }
    pub fn is_open(&self) -> bool {
        self.upgrade().is_ok()
    }
}

pub struct Connection {
    id: LoginId,
    client: client::Handle<host::Client>,
    host_key: String,
    host: String,
    port: u16,
    username: String,
    forwards: forward::Forwards,
    _gateway: Option<Arc<Self>>,
}

impl Connection {
    pub async fn connect(login: Login, gateway: Option<Arc<Self>>) -> Result<Arc<Self>> {
        let cfg = &login.config;
        ConnectionConfig::Ssh(cfg.clone())
            .validate()
            .map_err(|e| Error::Invalid(e.to_string()))?;
        if (cfg.jump_profile_id.is_some() || cfg.jump_host.is_some()) && gateway.is_none() {
            return Err(Error::Invalid("缺少指定的跳板机".into()));
        }
        let host = host::normalized(&cfg.host)?;
        let port = cfg.port;
        let username = cfg.username.trim().to_owned();
        let mut config = client::Config::default();
        config.keepalive_interval =
            (cfg.keepalive_secs > 0).then(|| Duration::from_secs(cfg.keepalive_secs.into()));
        config.keepalive_max = 3;
        config.nodelay = true;
        let config = Arc::new(config);
        let confirmed = Arc::new(OnceLock::new());
        let forwards = forward::Forwards::default();
        let handler = host::Client::new(&login, host.clone(), confirmed.clone(), forwards.remote());
        // Only the first hop resolves locally. Every later hop, including the
        // final host, is opened from its immediate authenticated predecessor.
        let connect = async {
            if let Some(previous) = &gateway {
                let stream = previous
                    .direct(&host, port, "127.0.0.1", 0)
                    .await?
                    .into_stream();
                client::connect_stream(config, stream, handler).await
            } else {
                let stream = timeout(IO_TIMEOUT, TcpStream::connect((host.as_str(), port)))
                    .await
                    .map_err(|_| Error::Timeout)??;
                stream.set_nodelay(true)?;
                client::connect_stream(config, stream, handler).await
            }
        };
        // First-use verification can wait on a human. It remains cancellable
        // by dropping the connection future.
        let mut client = timeout(Duration::from_secs(180), connect)
            .await
            .map_err(|_| Error::Timeout)??;
        let host_key = confirmed.get().cloned().ok_or(Error::Changed)?;
        auth::authenticate(&mut client, &login).await?;
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Ok(Arc::new(Self {
            id: LoginId(NEXT.fetch_add(1, Ordering::Relaxed)),
            client,
            host_key,
            host,
            port,
            username,
            forwards,
            _gateway: gateway,
        }))
    }
    pub fn reference(self: &Arc<Self>) -> SessionRef {
        SessionRef {
            id: self.id,
            connection: Arc::downgrade(self),
        }
    }
    /// A bounded idle timeout permits a long transfer while its server-side
    /// command sends heartbeat bytes. No shell is executed on the client.
    pub async fn remote_copy(&self, command: &str) -> Result<bool> {
        let mut channel = self.exec(command).await?;
        channel.eof().await?;
        let mut success = false;
        loop {
            match timeout(Duration::from_secs(25), channel.wait())
                .await
                .map_err(|_| Error::Timeout)?
            {
                Some(russh::ChannelMsg::ExitStatus { exit_status }) => success = exit_status == 0,
                Some(russh::ChannelMsg::ExitSignal { .. }) => return Ok(false),
                Some(russh::ChannelMsg::Close) | None => return Ok(success),
                _ => (),
            }
        }
    }
    pub fn id(&self) -> LoginId {
        self.id
    }
    pub fn is_open(&self) -> bool {
        !self.client.is_closed()
    }
    pub fn matches(&self, host: &str, port: u16, user: &str) -> bool {
        host::normalized(host).is_ok_and(|h| h == self.host)
            && self.port == port
            && self.username == user.trim()
    }
    pub fn host_key(&self) -> &str {
        &self.host_key
    }

    async fn session(&self) -> Result<Channel> {
        Ok(timeout(IO_TIMEOUT, self.client.channel_open_session())
            .await
            .map_err(|_| Error::Timeout)??)
    }
    async fn direct(
        &self,
        host: &str,
        port: u16,
        origin: &str,
        source_port: u16,
    ) -> Result<Channel> {
        Ok(timeout(
            IO_TIMEOUT,
            self.client.channel_open_direct_tcpip(
                host,
                u32::from(port),
                origin,
                u32::from(source_port),
            ),
        )
        .await
        .map_err(|_| Error::Timeout)??)
    }
    pub async fn sftp(&self) -> Result<Channel> {
        let channel = self.session().await?;
        channel.request_subsystem(true, "sftp").await?;
        accepted(channel).await
    }
    pub async fn exec(&self, command: &str) -> Result<Channel> {
        let channel = self.session().await?;
        channel.exec(true, command.as_bytes()).await?;
        accepted(channel).await
    }
}

async fn accepted(mut channel: Channel) -> Result<Channel> {
    timeout(IO_TIMEOUT, async move {
        loop {
            match channel.wait().await {
                Some(russh::ChannelMsg::Success) => return Ok(channel),
                Some(russh::ChannelMsg::WindowAdjusted { .. }) => (),
                _ => return Err(Error::Invalid("服务器拒绝了通道请求".into())),
            }
        }
    })
    .await
    .map_err(|_| Error::Timeout)?
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.forwards.stop_all();
    }
}

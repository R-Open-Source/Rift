//! RiftServer. A private iroh relay and a pinned QUIC directory endpoint
//! share one TCP listener. Neither component launches a shell.
mod database;
use anyhow::{Context, Result};
pub use database::Database;
use iroh::{Endpoint, endpoint::Connection};
use iroh_relay::server::{Access, AccessControl, ClientRequest, RelayConfig, Server, ServerConfig};
use rift_link::protocol::{CONTROL, MAX_WIRE, Reply, TIMEOUT, encode};
use std::{
    fmt,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Semaphore, task::JoinHandle, time::timeout};

struct Admission(Arc<Database>);
impl fmt::Debug for Admission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairedDevices")
    }
}
impl AccessControl for Admission {
    async fn on_connect(&self, req: &ClientRequest) -> Access {
        let db = self.0.clone();
        let id = req.endpoint_id();
        if matches!(
            tokio::task::spawn_blocking(move || db.admitted(id)).await,
            Ok(Ok(true))
        ) {
            Access::Allow
        } else {
            Access::Deny { reason: None }
        }
    }
}
pub struct RiftServer {
    relay: Server,
    address: SocketAddr,
    control: Endpoint,
    connections: JoinHandle<()>,
}

impl RiftServer {
    pub async fn start(
        db: Arc<Database>,
        addr: SocketAddr,
        udp: Option<SocketAddr>,
    ) -> Result<Self> {
        let mut config = ServerConfig::default();
        let mut relay = RelayConfig::new(addr);
        relay.access = Arc::new(Admission(db.clone()));
        config.relay = Some(relay);
        let relay = Server::spawn(config).await.context("中继服务启动失败")?;
        let address = relay.http_addr().context("缺少中继监听地址")?;
        let local = if address.ip().is_unspecified() {
            let loopback: IpAddr = if address.is_ipv4() {
                std::net::Ipv4Addr::LOCALHOST.into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            };
            SocketAddr::new(loopback, address.port())
        } else {
            address
        };
        let relay_config = iroh::RelayConfig::new(format!("http://{local}").parse()?, None);
        let mut control = Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(db.secret())
            .alpns(vec![CONTROL.to_vec()])
            .relay_mode(iroh::RelayMode::Custom(
                [relay_config].into_iter().collect(),
            ))
            .clear_ip_transports();
        if let Some(bind) = udp {
            control = control.bind_addr(bind)?;
        }
        let control = control.bind().await?;
        timeout(TIMEOUT, control.online())
            .await
            .context("内部中继未就绪")?;
        let ep = control.clone();
        let connections = tokio::spawn(async move {
            let limit = Arc::new(Semaphore::new(64));
            while let Some(incoming) = ep.accept().await {
                let Ok(permit) = limit.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                let db = db.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Ok(Ok(conn)) = timeout(TIMEOUT, incoming).await {
                        let _ = serve_connection(conn, db).await;
                    }
                });
            }
        });
        Ok(Self {
            relay,
            address,
            control,
            connections,
        })
    }
    /// Aggregate transport counter. Never records packet contents.
    pub fn relayed_bytes(&self) -> u64 {
        self.relay.metrics().server.bytes_sent.get()
    }
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    pub fn udp_address(&self) -> Option<SocketAddr> {
        self.control.bound_sockets().into_iter().next()
    }
    pub async fn run(mut self, stop: impl Future<Output = ()>) -> Result<()> {
        tokio::select! {
            _=stop=>self.shutdown().await,
            result=self.relay.join()=>{
                self.connections.abort();
                self.control.close().await;
                result??;
                anyhow::bail!("中继任务已退出")
            },
            _=&mut self.connections=>anyhow::bail!("控制服务已退出")
        }
    }
    pub async fn shutdown(self) -> Result<()> {
        self.connections.abort();
        self.control.close().await;
        self.relay.shutdown().await?;
        Ok(())
    }
}

async fn serve_connection(conn: Connection, db: Arc<Database>) -> Result<()> {
    let caller = conn.remote_id();
    // Public UDP reaches the authenticated QUIC endpoint without the
    // relay's upgrade hook. Gate it before allocating an RPC buffer.
    let check = db.clone();
    if !tokio::task::spawn_blocking(move || check.admitted(caller)).await?? {
        conn.close(1u32.into(), b"denied");
        return Ok(());
    }
    loop {
        let (mut send, mut recv) = timeout(Duration::from_secs(45), conn.accept_bi()).await??;
        let bytes = timeout(TIMEOUT, recv.read_to_end(MAX_WIRE)).await??;
        let request = serde_json::from_slice(&bytes)?;
        let handler = db.clone();
        let mut reply = tokio::task::spawn_blocking(move || handler.handle(caller, request))
            .await?
            .unwrap_or(Reply::Unavailable);
        if let Reply::Directory { observed, .. } = &mut reply {
            *observed = conn.paths().iter().find_map(|p| match p.remote_addr() {
                iroh::TransportAddr::Ip(addr) => Some(*addr),
                _ => None,
            });
        }
        let data = encode(&reply)?;
        timeout(TIMEOUT, send.write_all(&data)).await??;
        send.finish()?;
    }
}

use crate::{
    DeviceKey, Invite, ServerAddress,
    crypto::{open, seal},
    protocol::{self, LEASE, MAX_CARD, MAX_WIRE, Reply, Request, TIMEOUT},
};
use anyhow::{Context, Result, bail, ensure};
use iroh::{Endpoint, EndpointId, endpoint::Connection};
use rift_terminal::WakeCallback;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    sync::{Mutex as AsyncMutex, Notify},
    time::timeout,
};
use zeroize::Zeroizing;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedTerminal {
    pub id: String,
    pub title: String,
    pub writable: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Presence {
    sessions: Vec<SharedTerminal>,
    direct: Vec<SocketAddr>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: EndpointId,
    pub name: String,
    pub owner: bool,
    pub online: bool,
    pub sessions: Vec<SharedTerminal>,
    pub(crate) direct: Vec<SocketAddr>,
}

#[derive(Default, Clone, PartialEq, Eq)]
pub struct Directory {
    pub peers: Vec<Peer>,
    pub revision: u64,
    pub error: Option<String>,
    pub connected: bool,
    /// A verified server control path saw an address on this same UDP socket.
    pub udp_observed: bool,
}

#[derive(Default)]
struct State {
    directory: Directory,
    confirmed: Option<Instant>,
    observed: Option<SocketAddr>,
}

fn context(server: EndpointId, id: EndpointId, purpose: &str) -> String {
    format!("rift/1/{server}/{id}/{purpose}")
}

async fn request(conn: &Connection, request: &Request) -> Result<Reply> {
    let bytes = protocol::encode(request)?;
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(&bytes).await?;
    send.finish()?;
    let bytes = recv.read_to_end(MAX_WIRE).await?;
    serde_json::from_slice(&bytes).context("服务端协议版本不兼容")
}

fn checked(reply: Reply) -> Result<Reply> {
    match reply {
        Reply::Denied => bail!("授权已失效，请在主设备重新配对"),
        Reply::Invalid => bail!("服务端拒绝了无效数据"),
        Reply::Unavailable => bail!("RiftServer 存储暂不可用"),
        Reply::Full => bail!("已达到配对设备上限"),
        reply => Ok(reply),
    }
}

async fn dial(ep: &Endpoint, address: &ServerAddress, relay_only: bool) -> Result<Connection> {
    let mut target = address.peer(address.id)?;
    // A pinned, authenticated UDP control connection reports the mapping
    // of this very socket. A blocked UDP port need not block pairing or sync.
    if !relay_only && let Some(port) = address.discovery_port {
        let url = url::Url::parse(&address.url)?;
        if let Some(host) = url.host_str()
            && let Ok(Ok(ips)) = timeout(
                Duration::from_secs(1),
                tokio::net::lookup_host((host.trim_matches(['[', ']']), port)),
            )
            .await
        {
            for ip in ips.take(8) {
                target = target.with_ip_addr(ip);
            }
        }
    }
    ep.connect(target, protocol::CONTROL)
        .await
        .context("无法连接 RiftServer")
}

impl DeviceKey {
    pub async fn pair(code: &str, name: &str) -> Result<Self> {
        let invite = Invite::parse(code)?;
        let ep = protocol::endpoint(invite.key(), &invite.server, protocol::CONTROL, true).await?;
        let result = timeout(TIMEOUT, async {
            let conn = dial(&ep, &invite.server, true).await?;
            let Reply::Pairing { capsule } = checked(request(&conn, &Request::Pairing).await?)?
            else {
                bail!("配对码已使用或已过期")
            };
            let device = invite.device(name, capsule)?;
            let label = seal(
                &device.group,
                &context(device.server.id, device.id(), "name"),
                &device.name,
            )?;
            let reply = checked(
                request(
                    &conn,
                    &Request::Enroll {
                        device: device.id(),
                        label,
                        bootstrap: device.owner,
                    },
                )
                .await?,
            )?;
            match reply {
                Reply::Enrolled { owner } if owner == device.owner => Ok(device),
                _ => bail!("配对信息不一致，请重新配对"),
            }
        })
        .await;
        ep.close().await;
        result.context("配对超时，请检查服务地址或重新生成配对码")?
    }
}

/// One active network identity per desktop. Data streams use independent
/// authenticated peer connections and never pass through the directory RPCs.
pub struct Link {
    pub(crate) endpoint: Endpoint,
    pub(crate) device: DeviceKey,
    control: AsyncMutex<Option<Connection>>,
    state: Mutex<State>,
    pub(crate) shares: Mutex<HashMap<String, crate::stream::HostEntry>>,
    pub(crate) runtime: Handle,
    pub(crate) wake: WakeCallback,
    pub(crate) refresh: Arc<Notify>,
    pub(crate) stopped: AtomicBool,
    pub(crate) relay_only: bool,
}
impl Link {
    pub async fn start(
        device: DeviceKey,
        relay_only: bool,
        wake: WakeCallback,
    ) -> Result<Arc<Self>> {
        let endpoint =
            protocol::endpoint(device.key(), &device.server, protocol::TERMINAL, relay_only)
                .await?;
        let link = Arc::new(Self {
            endpoint,
            device,
            control: AsyncMutex::new(None),
            state: Mutex::default(),
            shares: Mutex::default(),
            runtime: Handle::current(),
            wake,
            refresh: Arc::new(Notify::new()),
            stopped: AtomicBool::new(false),
            relay_only,
        });
        tokio::spawn(Self::monitor(Arc::downgrade(&link), link.refresh.clone()));
        crate::stream::accept_peers(&link);
        Ok(link)
    }
    pub fn device(&self) -> &DeviceKey {
        &self.device
    }
    pub fn directory(&self) -> Directory {
        self.state.lock().unwrap().directory.clone()
    }
    pub fn refresh(&self) {
        self.refresh.notify_one()
    }
    pub fn close(&self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            self.shares.lock().unwrap().clear();
            self.refresh();
            let endpoint = self.endpoint.clone();
            self.runtime.spawn(async move {
                endpoint.close().await;
            });
        }
    }

    pub(crate) async fn rpc(&self, req: Request) -> Result<Reply> {
        ensure!(!self.stopped.load(Ordering::Acquire), "设备连接已关闭");
        let mut slot = self.control.lock().await;
        let result = timeout(TIMEOUT, async {
            if slot.as_ref().is_none_or(|c| c.close_reason().is_some()) {
                *slot = Some(dial(&self.endpoint, &self.device.server, self.relay_only).await?);
            }
            request(slot.as_ref().unwrap(), &req).await
        })
        .await;
        match result {
            Ok(Ok(reply)) => checked(reply),
            _ => {
                *slot = None;
                bail!("无法连接 RiftServer，请检查服务与配对状态")
            }
        }
    }

    pub async fn invite(&self) -> Result<Zeroizing<String>> {
        ensure!(self.device.owner, "请在主设备上配对新设备");
        let (invite, capsule) = self.device.invitation()?;
        ensure!(
            matches!(
                self.rpc(Request::Invite {
                    invitation: invite.id(),
                    capsule
                })
                .await?,
                Reply::Invited
            ),
            "生成配对码失败"
        );
        invite.encode()
    }
    pub async fn revoke(&self, device: EndpointId) -> Result<()> {
        ensure!(
            matches!(self.rpc(Request::Revoke { device }).await?, Reply::Removed),
            "移除设备失败"
        );
        self.state
            .lock()
            .unwrap()
            .directory
            .peers
            .retain(|p| p.id != device);
        if device == self.device.id() {
            self.close()
        } else {
            self.refresh()
        }
        (self.wake)();
        Ok(())
    }

    pub(crate) fn allowed(&self, id: EndpointId) -> bool {
        if self.stopped.load(Ordering::Acquire) {
            return false;
        }
        let state = self.state.lock().unwrap();
        state.confirmed.is_some_and(|t| t.elapsed() < LEASE)
            && state.directory.peers.iter().any(|p| p.id == id)
    }

    async fn heartbeat(&self) -> Result<Directory> {
        let mut sessions: Vec<_> = self
            .shares
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.active())
            .map(|s| s.info.clone())
            .collect();
        sessions.sort_by(|a, b| a.title.cmp(&b.title).then(a.id.cmp(&b.id)));
        let direct = if self.relay_only {
            Vec::new()
        } else {
            crate::addresses::candidates(
                self.endpoint.addr().ip_addrs().copied(),
                self.state.lock().unwrap().observed,
                self.device.server.loopback(),
            )
        };
        let server = self.device.server.id;
        let key = &self.device.group;
        let card = seal(
            key,
            &context(server, self.device.id(), "presence"),
            &Presence { sessions, direct },
        )?;
        ensure!(card.len() <= MAX_CARD, "共享会话过多");
        let Reply::Directory {
            members,
            revision,
            observed,
        } = self.rpc(Request::Presence { card }).await?
        else {
            bail!("服务端未返回设备列表")
        };
        // Keep only the mapping observed by our authenticated server. Retire
        // it when the network changes rather than advertising stale endpoints.
        if !self.relay_only {
            let mapped = observed.filter(|addr| {
                crate::addresses::usable(*addr, false) && !crate::addresses::local(addr.ip())
            });
            let old = std::mem::replace(&mut self.state.lock().unwrap().observed, mapped);
            if old != mapped {
                if let Some(addr) = old {
                    self.endpoint.remove_external_addr(&addr).await;
                }
                if let Some(addr) = mapped {
                    self.endpoint.add_external_addr(addr).await;
                }
                self.refresh();
            }
        }
        ensure!(members.len() <= protocol::MAX_DEVICES, "设备列表异常");
        let mut peers = Vec::new();
        let mut registered = false;
        for m in members {
            if m.id == self.device.id() {
                registered = true;
                continue;
            }
            // Ignore any directory entry without a valid group seal bound to
            // the exact public key authenticated by the transport.
            let Ok(name) = open::<String>(key, &context(server, m.id, "name"), &m.label) else {
                continue;
            };
            let presence = m
                .card
                .and_then(|c| open::<Presence>(key, &context(server, m.id, "presence"), &c).ok());
            let online = presence.is_some();
            let Presence { sessions, direct } = presence.unwrap_or_default();
            peers.push(Peer {
                id: m.id,
                name,
                owner: m.owner,
                online,
                sessions,
                direct: crate::addresses::candidates(direct, None, self.device.server.loopback()),
            });
        }
        ensure!(registered, "当前设备已移除");
        Ok(Directory {
            revision,
            peers,
            connected: true,
            udp_observed: observed.is_some(),
            error: None,
        })
    }

    async fn monitor(weak: Weak<Self>, refresh: Arc<Notify>) {
        loop {
            let Some(link) = weak.upgrade() else { return };
            if link.stopped.load(Ordering::Acquire) {
                return;
            }
            let result = link.heartbeat().await;
            let changed = {
                let mut state = link.state.lock().unwrap();
                let directory = match result {
                    Ok(dir) => {
                        state.confirmed = Some(Instant::now());
                        dir
                    }
                    Err(e) => {
                        state.confirmed = None;
                        Directory {
                            error: Some(e.to_string()),
                            ..Default::default()
                        }
                    }
                };
                let changed = state.directory != directory;
                state.directory = directory;
                changed
            };
            if changed {
                (link.wake)()
            }
            drop(link);
            tokio::select! {
                _=refresh.notified()=>{},
                _=tokio::time::sleep(Duration::from_secs(3))=>{}
            }
        }
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        self.close()
    }
}

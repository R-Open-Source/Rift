//! A share is an explicit, revocable capability for an existing PTY.
//! Closing a viewer or a share never calls close() on the host shell.
use crate::{
    Link, SharedTerminal,
    protocol::{TERMINAL, TIMEOUT},
};
use anyhow::{Result, bail, ensure};
use iroh::{
    EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use rift_core::{
    ShellSession, StreamError, TerminalChange, TerminalEvent, TerminalFrame, TerminalSubscription,
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, mpsc},
    time::{interval, timeout},
};
use uuid::Uuid;
mod path;
mod viewer;
pub use viewer::{RemoteTerminal, Route, ViewStatus};

const MAX_FRAME: usize = 8 * 1024 * 1024;
const MAX_INPUT: usize = 1024 * 1024;
const MAX_EVENT: usize = 4096 + 9;
const MAX_SHARES: usize = 16;

#[derive(Serialize, Deserialize)]
enum Welcome {
    Available {
        frame: TerminalFrame,
        writable: bool,
    },
    Unavailable,
}

pub(crate) struct HostEntry {
    pub info: SharedTerminal,
    terminal: Weak<dyn ShellSession>,
    count: Arc<AtomicUsize>,
}
impl HostEntry {
    pub(crate) fn active(&self) -> bool {
        self.terminal.upgrade().is_some_and(|s| s.is_alive())
    }
}

/// The tab holds this guard. Stopping, restarting, closing, or changing
/// permissions invalidates the old share ID and all of its viewers.
pub struct Share {
    link: Weak<Link>,
    info: SharedTerminal,
    count: Arc<AtomicUsize>,
}
impl Share {
    pub fn info(&self) -> &SharedTerminal {
        &self.info
    }
    pub fn viewers(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }
}
impl Drop for Share {
    fn drop(&mut self) {
        if let Some(link) = self.link.upgrade() {
            link.shares.lock().unwrap().remove(&self.info.id);
            link.refresh();
        }
    }
}

impl Link {
    pub fn share(
        self: &Arc<Self>,
        terminal: Arc<dyn ShellSession>,
        title: &str,
        writable: bool,
    ) -> Result<Share> {
        ensure!(
            !self.stopped.load(Ordering::Acquire) && terminal.is_alive(),
            "终端未连接"
        );
        let title = title
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect::<String>();
        let info = SharedTerminal {
            id: Uuid::new_v4().to_string(),
            title,
            writable,
        };
        let mut shares = self.shares.lock().unwrap();
        shares.retain(|_, entry| entry.active());
        ensure!(shares.len() < MAX_SHARES, "最多同时共享 16 个终端");
        let count = Arc::new(AtomicUsize::new(0));
        shares.insert(
            info.id.clone(),
            HostEntry {
                info: info.clone(),
                terminal: Arc::downgrade(&terminal),
                count: count.clone(),
            },
        );
        drop(shares);
        self.refresh();
        Ok(Share {
            link: Arc::downgrade(self),
            info,
            count,
        })
    }
}

pub(crate) fn accept_peers(link: &Arc<Link>) {
    let endpoint = link.endpoint.clone();
    let weak = Arc::downgrade(link);
    link.runtime.spawn(async move {
        let limit = Arc::new(Semaphore::new(32));
        while let Some(incoming) = endpoint.accept().await {
            let Ok(permit) = limit.clone().try_acquire_owned() else {
                incoming.refuse();
                continue;
            };
            let weak = weak.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let Ok(Ok(connection)) = timeout(TIMEOUT, incoming).await else {
                    return;
                };
                if connection.alpn() != TERMINAL {
                    return;
                }
                let _ = serve(&connection, weak).await;
            });
        }
    });
}

struct ViewerCount(Arc<AtomicUsize>, Weak<Link>);
impl Drop for ViewerCount {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
        if let Some(link) = self.1.upgrade() {
            (link.wake)()
        }
    }
}

async fn serve(conn: &Connection, weak: Weak<Link>) -> Result<()> {
    let started = tokio::time::Instant::now();
    let peer = conn.remote_id();
    let (mut tx, mut rx) = timeout(TIMEOUT, conn.accept_bi()).await??;
    let id = String::from_utf8(receive(&mut rx, 64).await?)?;
    let choice = path::pin(conn, &tx, started).await?;
    let subscription = {
        let Some(link) = weak.upgrade() else {
            return Ok(());
        };
        // A new viewer can see a share before the next host heartbeat.
        // Refresh once without granting access before membership is confirmed.
        if !link.allowed(peer) && link.shares.lock().unwrap().contains_key(&id) {
            link.refresh();
            let _ = timeout(Duration::from_secs(2), async {
                while !link.allowed(peer) && !link.stopped.load(Ordering::Acquire) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await;
        }
        let shares = link.shares.lock().unwrap();
        shares
            .get(&id)
            .filter(|_| link.allowed(peer))
            .and_then(|entry| {
                let sub = entry.terminal.upgrade()?.subscribe_output().ok()?;
                entry.count.fetch_add(1, Ordering::AcqRel);
                (link.wake)();
                Some((
                    sub,
                    entry.info.writable,
                    ViewerCount(entry.count.clone(), weak.clone()),
                ))
            })
    };
    let Some((mut sub, writable, _viewer)) = subscription else {
        send(&mut tx, &serde_json::to_vec(&Welcome::Unavailable)?).await?;
        tx.finish()?;
        let _ = timeout(Duration::from_secs(2), tx.stopped()).await;
        return Ok(());
    };
    let frame = TerminalFrame {
        sequence: sub.initial.sequence,
        size: sub.initial.size,
        alternate_screen: sub.initial.alternate_screen,
        vt: std::mem::take(&mut sub.initial.vt),
    };
    let welcome = serde_json::to_vec(&Welcome::Available { frame, writable })?;
    ensure!(welcome.len() <= MAX_FRAME, "终端画面过大");
    let mut authorization = interval(Duration::from_millis(200));
    let monitor = path::monitor(conn, tx.clone(), choice, |_| {});
    let output = async {
        send(&mut tx, &welcome).await?;
        forward(&mut tx, sub).await
    };
    // Read and write are separate futures. A heartbeat must never cancel
    // a partially consumed packet and desynchronize the framing.
    tokio::select! {
        result=monitor=>result,
        result=output=>result,
        result=read_input(&mut rx,weak.clone(),peer,&id)=>result,
        _=async{
            loop{
                authorization.tick().await;
                let Some(link)=weak.upgrade() else{break};
                if !link.allowed(peer) || !link.shares.lock().unwrap().contains_key(&id){break}
            }
        }=>{conn.close(1u32.into(),b"share ended");Ok(())}
    }
}

async fn read_input(
    rx: &mut RecvStream,
    weak: Weak<Link>,
    peer: EndpointId,
    id: &str,
) -> Result<()> {
    loop {
        let bytes = receive(rx, MAX_INPUT).await?;
        if bytes.is_empty() {
            continue;
        }
        let Some(link) = weak.upgrade() else {
            return Ok(());
        };
        let shares = link.shares.lock().unwrap();
        let Some(entry) = shares.get(id) else {
            return Ok(());
        };
        // Never rely on the viewer to enforce read-only. Check again on
        // every write while holding the same lock as share revocation.
        ensure!(entry.info.writable && link.allowed(peer), "未授权输入");
        let Some(terminal) = entry.terminal.upgrade() else {
            return Ok(());
        };
        terminal.write_bytes(&bytes)?;
    }
}

async fn forward(tx: &mut SendStream, sub: TerminalSubscription) -> Result<()> {
    let (sender, mut events) = mpsc::channel(128);
    tokio::task::spawn_blocking(move || {
        while !sender.is_closed() {
            match sub.recv_timeout(Duration::from_millis(200)) {
                Ok(event) => {
                    if sender.try_send(event).is_err() {
                        break;
                    }
                }
                Err(StreamError::Timeout) => continue,
                Err(_) => break,
            }
        }
    });
    let mut tick = interval(Duration::from_secs(4));
    loop {
        tokio::select! {
            _=tick.tick()=>send(tx,&[]).await?,
            next=events.recv()=>{
                let Some(event)=next else {bail!("终端输出中断")};
                let data=event_bytes(&event);
                send(tx,&data).await?;
                if matches!(event.change,TerminalChange::Closed){
                    tx.finish()?;
                    let _=timeout(Duration::from_secs(2),tx.stopped()).await;
                    return Ok(())
                }
            }
        }
    }
}

/// Fixed big-endian length. Empty frames are keepalives. PTY contents
/// remain raw bytes across UTF-8, escape-sequence and NUL boundaries.
async fn send(tx: &mut SendStream, data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len())?;
    timeout(TIMEOUT, async {
        tx.write_all(&len.to_be_bytes()).await?;
        tx.write_all(data).await
    })
    .await??;
    Ok(())
}
async fn receive(rx: &mut RecvStream, max: usize) -> Result<Vec<u8>> {
    timeout(TIMEOUT, async {
        let mut header = [0; 4];
        rx.read_exact(&mut header).await?;
        let len = u32::from_be_bytes(header) as usize;
        ensure!(len <= max, "数据帧过大");
        let mut data = vec![0; len];
        if len > 0 {
            rx.read_exact(&mut data).await?;
        }
        Ok(data)
    })
    .await?
}

fn event_bytes(event: &TerminalEvent) -> Vec<u8> {
    let mut out = event.sequence.to_be_bytes().to_vec();
    match &event.change {
        TerminalChange::Output(bytes) => {
            out.push(1);
            out.extend_from_slice(bytes)
        }
        TerminalChange::Resized(size) => {
            out.push(2);
            out.extend_from_slice(&size.cols.to_be_bytes());
            out.extend_from_slice(&size.rows.to_be_bytes())
        }
        TerminalChange::Clear => out.push(3),
        TerminalChange::Closed => out.push(4),
    }
    out
}

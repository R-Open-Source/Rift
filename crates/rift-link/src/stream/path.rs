//! The relay can exchange encrypted connection setup packets during NAT
//! traversal. Do not send a terminal stream frame until a direct path is
//! available or our direct-connect deadline has actually expired.
use super::*;
use iroh::endpoint::PathId;
use noq::StreamAffinity;
use tokio::time::{Instant, timeout_at};

const NEGOTIATE: Duration = Duration::from_secs(2);
const CHECK: Duration = Duration::from_millis(200);

#[derive(Copy, Clone)]
pub(super) struct Choice {
    id: PathId,
    pub direct: bool,
    pub lan: bool,
    pub latency: u64,
}

fn preferred(conn: &Connection) -> Option<Choice> {
    let paths = conn.paths();
    let path = paths
        .iter()
        .min_by_key(|p| (!p.is_ip(), !p.is_selected(), p.rtt()))?;
    Some(Choice {
        id: path.id(),
        direct: path.is_ip(),
        lan: matches!(path.remote_addr(),iroh::TransportAddr::Ip(addr) if crate::addresses::local(addr.ip())),
        latency: path.rtt().as_millis() as u64,
    })
}

pub(super) async fn pin(
    conn: &Connection,
    stream: &SendStream,
    started: Instant,
) -> Result<Choice> {
    let mut changes = conn.paths_stream();
    let _ = timeout_at(started + NEGOTIATE, changes.wait_any(|p| p.is_ip())).await;
    let Some(chosen) = preferred(conn) else {
        bail!("无可用的终端传输路径")
    };
    stream.set_affinity(StreamAffinity::Sticky(chosen.id))?;
    Ok(chosen)
}

/// Sticky pins both original data and retransmissions. A vanished IP path
/// cannot silently spill buffered input onto the relay. When connectivity
/// returns the same ordered stream can move back to IP without replay.
pub(super) async fn monitor(
    conn: &Connection,
    stream: SendStream,
    initial: Choice,
    update: impl Fn(Choice),
) -> Result<()> {
    let mut last = Some(initial.id);
    let mut tick = interval(CHECK);
    loop {
        tick.tick().await;
        let choice = preferred(conn);
        let next = choice.map(|c| c.id);
        if next != last {
            stream.set_affinity(next.map_or(StreamAffinity::Block, StreamAffinity::Sticky))?;
            last = next;
        }
        if let Some(path) = choice {
            update(path)
        }
    }
}

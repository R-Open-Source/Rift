//! Only the public device identity is used for authorization. Never trust a
//! caller-supplied "from" field. One bounded request per QUIC stream.
use anyhow::{Result, ensure};
use iroh::{Endpoint, EndpointId, RelayConfig, RelayMode, SecretKey, endpoint::presets};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const CONTROL: &[u8] = b"rift/directory/1";
pub const TERMINAL: &[u8] = b"rift/terminal/1";
pub const MAX_DOCUMENT: usize = 2 * 1024 * 1024;
pub const MAX_CARD: usize = 16 * 1024;
pub const MAX_DEVICES: usize = 24;
pub const MAX_WIRE: usize = MAX_DOCUMENT + 4096;
pub const INVITE_TTL: u64 = 600;
pub const LEASE: Duration = Duration::from_secs(12);
pub const TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Serialize, Deserialize)]
pub enum Request {
    Pairing,
    Enroll {
        device: EndpointId,
        label: String,
        bootstrap: bool,
    },
    Presence {
        card: String,
    },
    Invite {
        invitation: EndpointId,
        capsule: String,
    },
    Revoke {
        device: EndpointId,
    },
    Get,
    Put {
        base: u64,
        envelope: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Member {
    pub id: EndpointId,
    pub label: String,
    pub owner: bool,
    pub card: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Pairing {
        capsule: Option<String>,
    },
    Enrolled {
        owner: bool,
    },
    Directory {
        members: Vec<Member>,
        observed: Option<std::net::SocketAddr>,
        revision: u64,
    },
    Invited,
    Removed,
    Document {
        revision: u64,
        envelope: Option<String>,
    },
    Saved {
        revision: u64,
    },
    Conflict,
    Denied,
    Invalid,
    Full,
    Unavailable,
}

pub fn encode(item: &impl Serialize) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(item)?;
    ensure!(bytes.len() <= MAX_WIRE, "数据超过单次同步上限");
    Ok(bytes)
}

pub async fn endpoint(
    secret: SecretKey,
    address: &crate::ServerAddress,
    alpn: &[u8],
    relay_only: bool,
) -> Result<Endpoint> {
    address.validate()?;
    let relay = RelayConfig::new(address.url.parse()?, None);
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .ca_tls_config(iroh_relay::tls::CaTlsConfig::system())
        .relay_mode(RelayMode::Custom([relay].into_iter().collect()))
        .alpns(vec![alpn.to_vec()]);
    if relay_only {
        builder = builder.clear_ip_transports();
    }
    Ok(builder.bind().await?)
}

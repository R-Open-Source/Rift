use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use snow::{Builder, HandshakeState, TransportState};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const SERVICE: &str = "rift";
pub const API: u16 = 1;
pub const CLIENTS: [&str; 3] = ["rift-desktop", "rift-android", "rift-ios"];
pub const OPERATIONS: &[(&str, &str)] = &[
    ("space.describe", "rift:connect"),
    ("bootstrap.create", "rift:manage"),
    ("identity.bind", "rift:connect"),
    ("pairing.get", "rift:connect"),
    ("devices.enroll", "rift:connect"),
    ("directory.refresh", "rift:connect"),
    ("devices.invite", "rift:manage"),
    ("devices.remove", "rift:manage"),
    ("devices.leave", "rift:connect"),
    ("library.get", "rift:sync"),
    ("library.put", "rift:sync"),
];
pub const MAX_DOCUMENT: usize = 2 * 1024 * 1024;
pub const MAX_WIRE: usize = MAX_DOCUMENT + 8192;
pub const MAX_DEVICES: usize = 24;
pub const INVITE_TTL: u64 = 600;
const BLOCK: usize = 48 * 1024;
const TAG: usize = 16;
const NOISE: &str = "Noise_IK_25519_ChaChaPoly_SHA256";
pub type Key = [u8; 32];

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub public: Key,
    private: Key,
}
impl Identity {
    pub fn generate() -> Result<Self> {
        let pair = Builder::new(NOISE.parse()?).generate_keypair()?;
        let secret = Zeroizing::new(pair.private);
        Ok(Self {
            private: secret.as_slice().try_into()?,
            public: pair.public.as_slice().try_into()?,
        })
    }
    pub fn initiator(&self, server: &Key, prologue: &[u8]) -> Result<HandshakeState> {
        Ok(Builder::new(NOISE.parse()?)
            .local_private_key(&self.private)?
            .remote_public_key(server)?
            .prologue(prologue)?
            .build_initiator()?)
    }
    pub fn responder(&self, prologue: &[u8]) -> Result<HandshakeState> {
        Ok(Builder::new(NOISE.parse()?)
            .local_private_key(&self.private)?
            .prologue(prologue)?
            .build_responder()?)
    }
}

pub fn namespace(issuer: &str, sub: &str, space: &str) -> String {
    let data = serde_json::to_vec(&(SERVICE, API, issuer, sub, space)).expect("string tuple");
    format!("{:x}", Sha256::digest(data))
}
pub fn fingerprint(key: &Key) -> String {
    B64.encode(Sha256::digest(key))
}
pub fn prologue(owner: &str, client: &str, session: &str) -> Vec<u8> {
    serde_json::to_vec(&("rift/bind/1", owner, client, session)).expect("string tuple")
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Space {
    pub server: Key,
    pub initialized: bool,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BootstrapRequest {
    pub server: Key,
    pub temporary: Key,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "op", rename_all = "snake_case")]
pub enum Request {
    Pairing,
    Enroll { public: Key, name: String },
    Directory,
    Invite { temporary: Key, capsule: String },
    Remove { public: Key },
    Leave,
    Get,
    Put { base: u64, envelope: String },
}
impl Request {
    pub fn operation(&self) -> &'static str {
        match self {
            Self::Pairing => "pairing.get",
            Self::Enroll { .. } => "devices.enroll",
            Self::Directory => "directory.refresh",
            Self::Invite { .. } => "devices.invite",
            Self::Remove { .. } => "devices.remove",
            Self::Leave => "devices.leave",
            Self::Get => "library.get",
            Self::Put { .. } => "library.put",
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub public: Key,
    pub name: String,
    pub owner: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, tag = "result", rename_all = "snake_case")]
pub enum Reply {
    Invitation {
        capsule: Option<String>,
    },
    Members {
        devices: Vec<Member>,
        revision: u64,
    },
    Document {
        revision: u64,
        envelope: Option<String>,
    },
    Saved {
        revision: u64,
    },
    Done,
}

// Noise IK authenticates possession of a temporary or long-lived identity.
// Never perform a write based on the first handshake flight. The initiator
// must send a transport message after receiving the fresh responder flight.
pub fn write_hello(h: &mut HandshakeState) -> Result<Vec<u8>> {
    let mut packet = vec![0; 256];
    let n = h.write_message(&[], &mut packet)?;
    packet.truncate(n);
    Ok(packet)
}
pub fn read_hello(h: &mut HandshakeState, msg: &[u8]) -> Result<()> {
    ensure!(
        msg.len() <= 256 && h.read_message(msg, &mut [0; 256])? == 0,
        "设备握手无效"
    );
    Ok(())
}

/// Route preserves unary message boundaries. Split one JSON document into
/// bounded Noise records. The encrypted first field is the full byte count,
/// so dropping a valid final record cannot yield a shorter valid message.
pub struct Channel(TransportState);
impl Channel {
    pub fn new(h: HandshakeState) -> Result<Self> {
        Ok(Self(h.into_transport_mode()?))
    }
    pub fn seal<T: Serialize>(
        &mut self,
        op: &str,
        id: Option<&str>,
        payload: T,
    ) -> Result<Vec<u8>> {
        let mut raw = Zeroizing::new(Vec::from([0u8; 4]));
        serde_json::to_writer(&mut *raw, &(op, id, payload))?;
        let len = raw.len();
        ensure!(len <= MAX_DOCUMENT + 4096, "数据超出同步上限");
        raw[..4].copy_from_slice(&(len as u32).to_be_bytes());
        let mut cipher = vec![0; len + len.div_ceil(BLOCK) * TAG];
        let mut pos = 0;
        for block in raw.chunks(BLOCK) {
            pos += self.0.write_message(block, &mut cipher[pos..])?;
        }
        cipher.truncate(pos);
        Ok(cipher)
    }
    pub fn open<T: DeserializeOwned>(
        &mut self,
        op: &str,
        id: Option<&str>,
        msg: &[u8],
    ) -> Result<T> {
        ensure!((TAG + 4..=MAX_WIRE).contains(&msg.len()), "密文长度无效");
        let mut raw = Zeroizing::new(vec![0u8; msg.len()]);
        let mut pos = 0;
        for packet in msg.chunks(BLOCK + TAG) {
            ensure!(packet.len() > TAG, "无效的记录");
            pos += self.0.read_message(packet, &mut raw[pos..])?;
        }
        ensure!(
            pos >= 4 && u32::from_be_bytes(raw[..4].try_into()?) as usize == pos,
            "密文不完整"
        );
        let (actual, key, payload): (String, Option<String>, T) =
            serde_json::from_slice(&raw[4..pos])?;
        ensure!(actual == op && key.as_deref() == id, "操作不匹配");
        Ok(payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn channels() -> (Channel, Channel) {
        let alice = Identity::generate().unwrap();
        let server = Identity::generate().unwrap();
        let p = prologue("space", "rift-desktop", "session");
        let mut a = alice.initiator(&server.public, &p).unwrap();
        let mut b = server.responder(&p).unwrap();
        let first = write_hello(&mut a).unwrap();
        let mut other = server.responder(b"unrelated session").unwrap();
        assert!(read_hello(&mut other, &first).is_err());
        read_hello(&mut b, &first).unwrap();
        assert_eq!(b.get_remote_static().unwrap(), alice.public);
        read_hello(&mut a, &write_hello(&mut b).unwrap()).unwrap();
        (Channel::new(a).unwrap(), Channel::new(b).unwrap())
    }
    #[test]
    fn connection_and_operation_bound_large_document() {
        let (mut a, mut b) = channels();
        let body = "x".repeat(MAX_DOCUMENT);
        let msg = a.seal("library.put", Some("key"), &body).unwrap();
        assert!(msg.len() <= MAX_WIRE);
        assert_eq!(
            b.open::<String>("library.put", Some("key"), &msg).unwrap(),
            body
        );
        assert!(b.open::<String>("library.put", Some("key"), &msg).is_err());
        let (mut a, mut b) = channels();
        let msg = a.seal("library.put", None, &body).unwrap();
        assert!(
            b.open::<String>("library.put", None, &msg[..BLOCK + TAG])
                .is_err()
        );
        let (mut a, mut b) = channels();
        assert!(
            b.open::<String>(
                "library.get",
                None,
                &a.seal("devices.leave", None, 1).unwrap()
            )
            .is_err()
        );
    }
    #[test]
    fn user_and_space_partition_are_distinct() {
        let id = namespace("a", "bc", "d");
        assert_ne!(id, namespace("ab", "c", "d"));
        assert_ne!(id, namespace("a", "bc", "e"));
    }
}

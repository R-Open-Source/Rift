//! Rift's private device group. The directory only receives sealed payloads.
//! No OS shell, filesystem operations or desktop-specific IPC in this crate.
mod addresses;
use rift_library::crypto;
mod pairing;
pub mod protocol;

pub use iroh::EndpointId;
pub use pairing::{DeviceKey, Invite, ServerAddress};
mod client;
mod stream;
pub use client::{Directory, Link, Peer, SharedTerminal};
pub use stream::{RemoteTerminal, Route, Share, ViewStatus};
pub mod sync;

//! Rift / 1 over authenticated Reign Route connections. Account membership,
//! possession of a device secret, and possession of the library key are independent.
#[cfg(feature = "client")]
mod client;
pub mod wire;
#[cfg(feature = "client")]
pub use client::*;

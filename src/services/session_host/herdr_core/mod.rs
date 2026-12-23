//! Herdr Core (`hc`) sessions over its own JSON-RPC socket.

mod events;
mod host;
mod transport;

pub use host::HerdrCoreHost;

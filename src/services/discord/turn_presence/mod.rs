//! Activity of confirmed turn-mode channels, whose direct turns leave no row or mailbox token.

pub mod activity;
#[cfg(unix)]
mod safeguard;
pub mod supervisor;
pub mod typing_indicator;
#[cfg(unix)]
pub use safeguard::component as safeguard_component;

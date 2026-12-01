#[cfg(not(feature = "test-support"))]
pub(crate) mod args;
#[cfg(feature = "test-support")]
pub mod args;
pub(crate) mod build_info;
pub(crate) mod client;
pub(crate) mod dcserver;
pub(crate) mod dcserver_pg_bootstrap;
pub(crate) mod dcserver_restart_marker;
mod dcserver_restart_wait;
pub(crate) mod decision;
pub(crate) mod dev_instance;
pub(crate) mod direct;
pub(crate) mod discord;
pub(crate) mod discord_channel_create;
pub(crate) mod discord_thread_create;
pub(crate) mod discord_thread_create_lock;
pub(crate) mod doctor;
pub(crate) mod herdr;
pub(crate) mod init;
pub(crate) mod intake_outbox;
pub(crate) mod json_output;
pub(crate) mod monitoring;
pub(crate) mod o;
pub(crate) mod provider_cli;
pub(crate) mod query;
pub(crate) mod restart_terminal_proof;
#[cfg(not(feature = "test-support"))]
pub(crate) mod run;
#[cfg(feature = "test-support")]
pub mod run;
pub(crate) mod turn_lease;
pub(crate) mod utils;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// Re-export commonly used items
pub use dcserver::{handle_dcserver, handle_restart_dcserver};
pub use discord::{handle_discord_senddm, handle_discord_sendfile, handle_discord_sendmessage};
pub use init::handle_init;
pub(crate) use run::execute;
mod channel_provider;

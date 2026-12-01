macro_rules! __upper_host_vis_1 {
    ($v1_0:vis) => {
$v1_0 mod args;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_1!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_1!(pub(crate));
macro_rules! __upper_host_vis_2 {
    ($v2_0:vis) => {
$v2_0 mod build_info;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_2!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_2!(pub(crate));
macro_rules! __upper_host_vis_3 {
    ($v3_0:vis) => {
$v3_0 mod client;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_3!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_3!(pub(crate));
macro_rules! __upper_host_vis_4 {
    ($v4_0:vis) => {
$v4_0 mod dcserver;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_4!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_4!(pub(crate));
pub(crate) mod dcserver_pg_bootstrap;
pub(crate) mod dcserver_restart_marker;
mod dcserver_restart_wait;
pub(crate) mod decision;
pub(crate) mod dev_instance;
macro_rules! __upper_host_vis_10 {
    ($v10_0:vis) => {
$v10_0 mod direct;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_10!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_10!(pub(crate));
pub(crate) mod discord;
pub(crate) mod discord_channel_create;
pub(crate) mod discord_thread_create;
pub(crate) mod discord_thread_create_lock;
macro_rules! __upper_host_vis_15 {
    ($v15_0:vis) => {
$v15_0 mod doctor;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_15!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_15!(pub(crate));
macro_rules! __upper_host_vis_16 {
    ($v16_0:vis) => {
$v16_0 mod herdr;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_16!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_16!(pub(crate));
pub(crate) mod init;
pub(crate) mod intake_outbox;
pub(crate) mod json_output;
macro_rules! __upper_host_vis_20 {
    ($v20_0:vis) => {
$v20_0 mod monitoring;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_20!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_20!(pub(crate));
pub(crate) mod o;
pub(crate) mod provider_cli;
pub(crate) mod query;
pub(crate) mod restart_terminal_proof;
pub(crate) mod run;
pub(crate) mod turn_lease;
pub(crate) mod utils;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// Re-export commonly used items
pub use dcserver::{handle_dcserver, handle_restart_dcserver};
pub use discord::{handle_discord_senddm, handle_discord_sendfile, handle_discord_sendmessage};
pub use init::handle_init;
pub(crate) use run::execute;
mod channel_provider;

pub mod api;
mod api_limits;
pub mod auth;
pub mod bridge_deadline;
pub use adk_base::utils::dag;
pub mod discord;
mod env_flag;
pub use env_flag::env_flag;

#[cfg(any(test, feature = "test-support"))]
pub fn parse_env_flag_for_test(name: &str, raw: Option<&str>, default: bool) -> bool {
    raw.map_or(default, |raw| env_flag::parse_value(name, raw, default))
}

pub use adk_base::utils::format;
pub use adk_base::utils::github_links;
pub use adk_base::utils::home_path;
pub mod http_status;
pub mod input_validation;
pub mod loopback_url;
pub mod observed_task;
pub mod parsed_bytes;
pub use adk_base::utils::redact;
pub(crate) mod retention_days;
pub mod secret_file;
pub(crate) mod transition_lock;
pub use transition_lock::SessionTransitionGuard;
// #1099/#3792 WIP detector used by the Discord turn-end warning facade.
pub mod wip_detect;

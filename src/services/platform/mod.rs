//! Platform abstraction layer.
//!
//! Provides traits for OS-specific operations (binary lookup, process dump,
//! shell execution) so the rest of the codebase can be platform-agnostic.

pub mod binary_resolver;
mod dump_tool;
pub mod network;
pub(crate) mod private_file;
mod session_host_label;
pub use session_host_label::session_host_label;
#[cfg(any(test, feature = "test-support"))]
pub use session_host_label::with_session_host_label_path_for_test;
pub mod shell;
pub mod tmux;
#[cfg(windows)]
pub mod windows_file_stat;
#[cfg(windows)]
pub mod windows_job;

pub use binary_resolver::active_provider_context;
pub use binary_resolver::{
    BinaryResolution, apply_binary_resolution, merged_runtime_path, probe_provider_binary_version,
    resolve_agy_binary, resolve_provider_binary, with_provider_execution_context,
};
pub use dump_tool::capture_process_dump;
mod instance_identity;
pub use instance_identity::{SELF_INSTANCE_ID, resolve_self_instance_id_without_config};
pub use shell::hostname_short;

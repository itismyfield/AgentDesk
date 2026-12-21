pub mod activity;
pub mod busy_inject;
pub mod composer_lock;
pub mod dialog;
pub mod guarded_outcome;
pub mod hook_bundle;
pub mod hook_output_guard;
#[cfg(test)]
mod hook_output_guard_tests;
#[cfg(test)]
mod hook_payload_fixture_tests;
pub mod hook_registry;
pub mod hook_relay;
pub mod hook_server;
#[cfg(test)]
mod hook_server_memento_tests;
pub mod host_input;
pub mod input;
pub(crate) mod memento_feedback;
pub(crate) mod memento_writer_hook;
pub(super) mod prompt_readiness;
pub mod readiness;
pub mod session;
pub mod source_verify;
pub(crate) mod startup_dialog;
pub mod submission_fence;
pub mod transcript_tail;
pub mod tui_relay;

pub mod owner_input;

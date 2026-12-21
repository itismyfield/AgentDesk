//! Pane judgement, bounded tmux effects and prompt submission shared by the live input paths.

pub mod actor;
pub(crate) mod ansi;
pub mod human_frame;
pub mod input_key;
pub(crate) mod literal_chunks;
pub(crate) mod plan;
pub(crate) mod submission;

#[cfg(test)]
mod human_frame_tests;

pub mod target_epoch;
pub(crate) mod writer_lease;

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "isolated_fixture_tests.rs"]
pub mod test_support;

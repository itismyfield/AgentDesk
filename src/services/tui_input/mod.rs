//! Pane judgement, bounded tmux effects and prompt submission shared by the live input paths.

pub mod actor;
pub(crate) mod ansi;
pub mod bounded_tmux;
pub mod human_frame;
pub mod input_key;
pub(crate) mod literal_chunks;
pub(crate) mod submission;
pub mod submission_tmux;
pub use submission::Refusal as SubmissionRefusal;

#[cfg(test)]
mod bounded_tmux_tests;
#[cfg(test)]
mod human_frame_tests;

pub mod target_epoch;
pub(crate) mod writer_lease;

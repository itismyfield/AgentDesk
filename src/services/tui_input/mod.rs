//! Pane judgement, bounded tmux effects and prompt submission shared by the live input paths.

pub mod actor;
pub(crate) mod ansi;
pub mod bounded_tmux;
pub mod human_frame;
pub mod input_key;
pub(crate) mod literal_chunks;
pub(crate) mod plan;
pub(crate) mod submission;
pub mod submission_tmux;

#[cfg(test)]
mod bounded_tmux_tests;
#[cfg(test)]
mod human_frame_tests;

pub mod target_epoch;
pub(crate) mod writer_lease;
pub(crate) mod prompt_plan;
pub(crate) mod locks;

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod host_input_spy;
pub(crate) mod busy_inject;

#[cfg(unix)]
pub(crate) mod turn_entry;
pub(crate) mod herdr_before_start;
pub(crate) mod provider_io;
pub(crate) mod poll;

pub(crate) fn first_nonempty_str(payload: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        payload
            .get(*key)?
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    })
}
pub(crate) fn payload_text(payload: &serde_json::Value, keys: &[&str]) -> Option<String> {
    first_nonempty_str(payload, keys).or_else(|| payload_text(payload.get("payload")?, keys))
}


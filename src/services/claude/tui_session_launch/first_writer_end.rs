//! Keep the launcher's confirmed tmux absence for a Deferred writer that has no store yet.

use crate::services::claude::host_gate;
use crate::services::tmux_common;
use crate::services::tui_o::{
    channel_policy::Adoption,
    cutover,
    store::{clear_end, no_channel_store},
};
use crate::services::tui_prompt_dedupe::{
    binding_context::{self, SpawnNonceMarker},
    binding_events::{self, BindingTarget},
};

pub(in crate::services::claude) fn presence(
    tmux: &str,
    channel: Option<u64>,
) -> Result<bool, String> {
    let selected = channel.and_then(|channel| {
        let snapshot = cutover::boot_snapshot()?;
        let candidate = snapshot.output_candidate(channel)?;
        (candidate.peek() == Adoption::Deferred && candidate.child_surface().is_none())
            .then_some(channel)
    });
    let Some(channel) = selected else {
        return host_gate::session_exists(tmux);
    };
    // Hold the pane's source authority across the existing presence observation and its record.
    tmux_common::try_with_tmux_source_authority(tmux, |_| {
        let present = host_gate::session_exists(tmux)?;
        if !present && host_gate::tmux_marked(tmux) {
            remember_end(tmux, channel);
        }
        Ok(present)
    })
    .unwrap_or_else(|| host_gate::session_exists(tmux))
}

fn remember_end(tmux: &str, channel: u64) {
    let Some(root) = crate::config::runtime_root().filter(|root| no_channel_store(root, channel))
    else {
        return;
    };
    let SpawnNonceMarker::Known(nonce) = binding_context::observe_spawn_nonce_marker(tmux) else {
        return;
    };
    let host = binding_context::stable_host_identity();
    if !binding_context::execution_context("claude", &nonce).is_ok_and(|context| {
        context.channel_id == Some(channel)
            && context.tmux_session == tmux
            && context.host == host
            && context.owner_runtime_root.as_str() == root.to_string_lossy().as_ref()
    }) {
        return;
    }
    let Ok(Ok(events)) = binding_events::records_strict(channel) else {
        return;
    };
    let Some(binding) = events.iter().rev().find(|event| {
        event.tmux_session == tmux && !matches!(event.new, BindingTarget::Rejected { .. })
    }) else {
        return;
    };
    let (BindingTarget::Source(source) | BindingTarget::Resolved { source, .. }) = &binding.new
    else {
        return;
    };
    if binding.provider != "claude" || binding.execution_nonce.as_deref() != Some(&nonce) {
        return;
    }
    let end = clear_end::ClearEnd {
        channel,
        provider: "claude".into(),
        tmux_session: tmux.to_owned(),
        execution_nonce: nonce,
        source: source.clone(),
        binding_seq: events.last().map_or(0, |event| event.seq),
        host,
        ended_at: chrono::Utc::now(),
        basis: clear_end::LAUNCH_ABSENCE.into(),
    };
    if let Err(error) = clear_end::append_launch_absence(&root, end) {
        tracing::warn!(
            channel,
            error,
            "Claude launch end could not be kept for first adoption"
        );
    }
}

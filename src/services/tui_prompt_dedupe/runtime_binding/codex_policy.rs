//! Pinned source policy separates legacy use from unavailable verified evidence.

use super::*;
use crate::services::session_host::{self, TmuxSourceAuthority};
use crate::services::tmux_common as tc;
use crate::services::tui_prompt_dedupe::binding_context::{self, BindingContext, SpawnNonceMarker};

mod disposition_cache;
mod hold_detail;
pub use hold_detail::codex_verified_hold_detail;

#[derive(Clone)]
pub(super) struct PinnedIncarnation(Box<BindingContext>);

impl PinnedIncarnation {
    pub(super) fn into_context(self) -> BindingContext {
        *self.0
    }
}

#[derive(Clone)]
pub(super) enum SourcePolicyState {
    Legacy,
    VerifiedCurrent(PinnedIncarnation),
    VerifiedUnavailable,
}

pub(super) fn disposition(authority: &TmuxSourceAuthority<'_>) -> SourcePolicyState {
    // The canary also consults launch configuration, so it is always judged afresh.
    if authority.session() == crate::services::codex_tui::canary::CANARY_TMUX {
        return judge(authority).0;
    }
    let channel = {
        let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        state
            .channel_by_tmux
            .get(authority.session())
            .filter(|entry| entry.recorded_at.elapsed() <= SESSION_MAPPING_TTL)
            .map(|entry| entry.value)
    };
    disposition_cache::disposition(authority, channel, || judge(authority))
}

/// The pane's policy from its marker, canonical context and binding log, with the nonce read.
fn judge(authority: &TmuxSourceAuthority<'_>) -> (SourcePolicyState, Option<String>) {
    let observed = codex_verified::CanonicalObservation::read(authority.session());
    let nonce = observed.nonce().map(str::to_owned);
    (judge_observed(authority, &observed), nonce)
}

fn judge_observed(
    authority: &TmuxSourceAuthority<'_>,
    observed: &codex_verified::CanonicalObservation,
) -> SourcePolicyState {
    match codex_verified::observed_context(authority, observed) {
        Ok(Some(context)) => {
            return SourcePolicyState::VerifiedCurrent(PinnedIncarnation(Box::new(context)));
        }
        Err(_) => return SourcePolicyState::VerifiedUnavailable,
        Ok(None) => {}
    }
    if observed.nonce().is_none() {
        // Missing launch files cannot erase an already durable canary pin.
        return if authority.session() == crate::services::codex_tui::canary::CANARY_TMUX
            && match binding_events::codex::context_for_nonce(
                crate::services::codex_tui::canary::CANARY_CHANNEL,
                authority.session(),
                None,
            ) {
                Ok(Some(context)) => context.source_policy.as_deref() == Some("verified"),
                Err(_) => true,
                Ok(None) => false,
            } {
            SourcePolicyState::VerifiedUnavailable
        } else {
            SourcePolicyState::Legacy
        };
    }
    if let Some(context) = &observed.canonical {
        if context.source_policy.as_deref() != Some("verified") {
            return SourcePolicyState::Legacy;
        }
    }
    // The fixed canary log is launch evidence even before its marker was published.
    if authority.session() == crate::services::codex_tui::canary::CANARY_TMUX {
        match binding_events::codex::context_for_nonce(
            crate::services::codex_tui::canary::CANARY_CHANNEL,
            authority.session(),
            None,
        ) {
            Ok(Some(context)) if context.source_policy.as_deref() == Some("verified") => {
                return SourcePolicyState::VerifiedUnavailable;
            }
            Err(_) => return SourcePolicyState::VerifiedUnavailable,
            _ => {}
        }
        if crate::services::codex_tui::canary::enabled_for(authority.session()) {
            return SourcePolicyState::VerifiedUnavailable;
        }
    }
    SourcePolicyState::Legacy
}

pub fn codex_verified_requires_proof_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
) -> bool {
    !matches!(disposition(authority), SourcePolicyState::Legacy)
}

pub fn codex_verified_requires_proof(tmux: &str) -> bool {
    session_host::with_tmux_source_authority(
        tmux,
        codex_verified_requires_proof_under_source_authority,
    )
}

pub fn codex_verified_source_allowed_under_source_authority(
    authority: &TmuxSourceAuthority<'_>,
    path: &str,
    session_id: Option<&str>,
) -> bool {
    let context = match disposition(authority) {
        SourcePolicyState::Legacy => return true,
        SourcePolicyState::VerifiedUnavailable => return false,
        SourcePolicyState::VerifiedCurrent(pin) => pin.into_context(),
    };
    let Ok(fold) = binding_events::codex::read_ownership(&context) else {
        return false;
    };
    let Some(proof) = fold.verified else {
        return false;
    };
    let binding = TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::CodexTui,
        output_path: path.to_owned(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(session_id.unwrap_or(&proof.source.session_id).to_owned()),
        last_offset: 0,
        relay_last_offset: Some(0),
    };
    codex_verified::consumer_allowed(authority, &binding)
}

pub fn codex_verified_source_allowed(tmux: &str, path: &str, session_id: Option<&str>) -> bool {
    session_host::with_tmux_source_authority(tmux, |a| {
        codex_verified_source_allowed_under_source_authority(a, path, session_id)
    })
}

pub fn codex_verified_input_blocked(tmux: &str) -> bool {
    session_host::with_tmux_source_authority(tmux, |authority| match disposition(authority) {
        SourcePolicyState::Legacy => false,
        SourcePolicyState::VerifiedUnavailable => true,
        SourcePolicyState::VerifiedCurrent(_) => {
            let binding = with_runtime_binding_state_under_source_authority(authority, |state| {
                state
                    .runtime_by_tmux
                    .get(authority.session())
                    .map(|entry| entry.value.clone())
            });
            !binding.is_some_and(|binding| codex_verified::consumer_allowed(authority, &binding))
        }
    })
}

pub fn codex_verified_hold_reason(tmux: &str) -> &'static str {
    session_host::with_tmux_source_authority(tmux, |authority| {
        let SpawnNonceMarker::Known(nonce) =
            binding_context::observe_spawn_nonce_marker(authority.session())
        else {
            return "verified_unavailable";
        };
        let Ok(context) = binding_context::execution_context("codex", &nonce) else {
            return "verified_unavailable";
        };
        if context.execution_nonce != nonce
            || context.tmux_session != authority.session()
            || context.owner_runtime_root != session_host::current_tmux_owner_marker()
        {
            return "verified_unavailable";
        }
        if context.source_policy.as_deref() != Some("verified") {
            return "binding_missing";
        }
        if !binding_events::codex::read_ownership(&context)
            .is_ok_and(|fold| fold.verified.is_some() && fold.pending.is_empty())
        {
            return "verified_unavailable";
        }
        let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        if !state.runtime_by_tmux.contains_key(tmux) {
            return "binding_missing";
        }
        "source_identity_mismatch"
    })
}

pub fn codex_verified_channel_requires_proof(channel: u64) -> bool {
    verified_panes(channel)
        .into_iter()
        .any(|tmux| codex_verified_requires_proof(&tmux))
}

pub fn codex_verified_channel_delivery_allowed(channel: u64) -> bool {
    let panes = verified_panes(channel);
    panes
        .into_iter()
        .all(|tmux| !codex_verified_input_blocked(&tmux))
}

/// Whether each of `events` may bind its source; a pane's policy is judged once for all its events,
/// under one hold of its source authority.
pub fn codex_verified_events_allowed(events: &[&binding_events::BindingEvent]) -> Vec<bool> {
    let mut allowed = vec![true; events.len()];
    let mut panes: Vec<&str> = (events.iter())
        .filter(|event| event.provider == "codex")
        .map(|event| event.tmux_session.as_str())
        .collect();
    panes.sort_unstable();
    panes.dedup();
    for pane in panes {
        session_host::with_tmux_source_authority(pane, |authority| {
            let policy = disposition(authority);
            for (verdict, event) in allowed.iter_mut().zip(events) {
                if event.provider == "codex" && event.tmux_session == pane {
                    *verdict = event_allowed(&policy, event);
                }
            }
        });
    }
    allowed
}

fn event_allowed(policy: &SourcePolicyState, event: &binding_events::BindingEvent) -> bool {
    let context = match policy {
        SourcePolicyState::Legacy => return true,
        SourcePolicyState::VerifiedUnavailable => return false,
        SourcePolicyState::VerifiedCurrent(pin) => pin.0.as_ref(),
    };
    if event.execution_nonce.as_deref() != Some(&context.execution_nonce)
        || event.channel_id != context.channel_id.unwrap_or(0)
    {
        return false;
    }
    let source = match &event.new {
        binding_events::BindingTarget::Source(source)
        | binding_events::BindingTarget::Resolved { source, .. } => source,
        _ => return true,
    };
    binding_events::codex::proof_at_seq(context, event.seq)
        .is_ok_and(|proof| proof.is_some_and(|proof| &proof.source == source))
}

pub fn codex_verified_o_source_allowed(channel: u64, source: &binding_events::SourceId) -> bool {
    #[cfg(all(any(test, feature = "test-support"), unix))]
    crate::services::tui_o::writer::test_support::restart_policy_call(channel);
    // O's cursor keeps the dev it first stored; the proof reads the file's dev now.
    let same = crate::services::tui_o::shadow::capture::same_file;
    verified_panes(channel).into_iter().all(|tmux| {
        session_host::with_tmux_source_authority(&tmux, |authority| {
            owned_source_allowed(authority, source, same)
        })
    })
}

fn owned_source_allowed(
    authority: &TmuxSourceAuthority<'_>,
    source: &binding_events::SourceId,
    proves: fn(&binding_events::SourceId, &binding_events::SourceId) -> bool,
) -> bool {
    let context = match disposition(authority) {
        SourcePolicyState::Legacy => return true,
        SourcePolicyState::VerifiedUnavailable => return false,
        SourcePolicyState::VerifiedCurrent(pin) => pin.into_context(),
    };
    let Ok(fold) = binding_events::codex::read_ownership(&context) else {
        return false;
    };
    fold.verified.is_some()
        && !fold.conflicted
        && fold.pending.is_empty()
        && binding_events::binding_events_since(context.channel_id.unwrap_or(0), 0).is_ok_and(
            |events| {
                events.iter().any(|event| {
                    binding_events::codex::proof_at_seq(&context, event.seq)
                        .is_ok_and(|proof| proof.is_some_and(|proof| proves(&proof.source, source)))
                })
            },
        )
}

fn verified_panes(channel: u64) -> Vec<String> {
    let mut panes = {
        let state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        state
            .channel_by_tmux
            .iter()
            .filter(|(_, entry)| entry.value == channel)
            .map(|(tmux, _)| tmux.clone())
            .collect::<Vec<_>>()
    };
    if panes.is_empty() && channel == crate::services::codex_tui::canary::CANARY_CHANNEL {
        panes.push(crate::services::codex_tui::canary::CANARY_TMUX.to_owned());
    }
    panes
}

pub(crate) fn herdr_bootstrap_pin(channel: u64) -> Result<String, &'static str> {
    use crate::services::codex_tui::canary::CANARY_TMUX;
    if !crate::services::herdr_launch::herdr_canary(channel) {
        return Err("not_herdr_canary");
    }
    if verified_panes(channel) != [CANARY_TMUX] {
        return Err("pane_registered");
    }
    session_host::with_tmux_source_authority(CANARY_TMUX, |authority| {
        if binding_context::observe_spawn_nonce_marker(CANARY_TMUX) != SpawnNonceMarker::Absent {
            return Err("spawn_nonce_present");
        }
        let ext = session_host::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT;
        for path in [
            session_host::session_temp_path_read_only(CANARY_TMUX, ext),
            session_host::legacy_tmp_session_path(CANARY_TMUX, ext),
        ] {
            match std::fs::read(path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Ok(bytes)
                    if serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(
                        &bytes,
                    )
                    .is_ok_and(|marker| !marker.contains_key("codex_ownership")) => {}
                _ => return Err("rollout_owned"),
            }
        }
        let context = binding_events::codex::context_for_nonce(channel, CANARY_TMUX, None)
            .map_err(|_| "pin_unreadable")?
            .ok_or("no_verified_pin")?;
        if context.owner_runtime_root != session_host::current_tmux_owner_marker()
            || context.host != binding_context::stable_host_identity()
            || context.source_policy.as_deref() != Some("verified")
            || !matches!(
                disposition(authority),
                SourcePolicyState::VerifiedUnavailable
            )
        {
            return Err("source_not_pin_blocked");
        }
        Ok(context.execution_nonce)
    })
}

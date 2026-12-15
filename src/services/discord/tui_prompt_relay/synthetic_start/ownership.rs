//! Synthetic turn ownership observations and matching predicates.

use super::*;

#[derive(Debug)]
pub(in crate::services::discord::tui_prompt_relay) struct TuiDirectSyntheticTurnClaim {
    pub(in crate::services::discord::tui_prompt_relay) relay_owner: ExternalInputRelayOwner,
    pub(in crate::services::discord::tui_prompt_relay) claimed: bool,
}

/// #3358 — offset-authority handover for synthetic inflight creation.
///
/// A synthetic is born at the lagging `relay_last_offset()`; when that lags the
/// watcher's delivered frontier (#3017), a later same-identity re-claim re-seeds
/// the row backward → trips the monotonicity guards (the incident). CARRY-FORWARD
/// the frontier so the synthetic is born at/above every delivered byte.
///
/// #3358 round 2 — GATED: `committed_relay_offset` is `Some` ONLY when the gating
/// accessor proved the watermark belongs to the CURRENT wrapper. After a restart
/// the stream resets to 0; a stale PREVIOUS-generation watermark must NOT clamp
/// forward — that marks future bytes below it as delivered → CONTENT SKIP (worse
/// than the original ERROR-only bug). On mismatch the frontier is `None` and we
/// fall back to pre-fix seeding (`relay_last_offset` only): the rare monotonicity
/// ERROR beats a skip, and backward writes outside this handover stay guarded.
pub(in crate::services::discord) fn synthetic_start_offset_carry_forward(
    relay_last_offset: u64,
    committed_relay_offset: Option<u64>,
) -> u64 {
    relay_last_offset.max(committed_relay_offset.unwrap_or(0))
}

pub(in crate::services::discord::tui_prompt_relay) fn tui_direct_watcher_can_own_output(
    watchers: &super::super::super::TmuxWatcherRegistry,
    tmux_session_name: &str,
    output_path: Option<&Path>,
) -> bool {
    let watcher_alive = watchers
        .tmux_session_live_for_relay(tmux_session_name)
        .is_some_and(|live| live);
    if !watcher_alive {
        return false;
    }
    match output_path {
        Some(output_path) => watchers
            .watcher_output_path(tmux_session_name)
            .is_some_and(|watcher_path| Path::new(&watcher_path) == output_path),
        None => true,
    }
}

pub(in crate::services::discord::tui_prompt_relay) fn tui_direct_synthetic_relay_owner(
    watcher_can_own: bool,
    session_bound_discord_delivery_enabled: bool,
    live_producer_present: bool,
    covers_output: bool,
) -> ExternalInputRelayOwner {
    if watcher_can_own {
        ExternalInputRelayOwner::TmuxWatcher
    } else if session_bound_discord_delivery_enabled && live_producer_present && covers_output {
        ExternalInputRelayOwner::SessionBoundRelay
    } else {
        ExternalInputRelayOwner::BridgeAdapter
    }
}

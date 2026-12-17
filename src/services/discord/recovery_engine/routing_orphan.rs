//! #3869: restart-time routing-orphan finalization.
//!
//! `recovery_engine::restore_inflight_turns` re-validates each persisted
//! in-flight turn's bot/channel routing on boot. When that validation fails the
//! row is either GENUINELY ORPHANED (its channel was re-bound to a different
//! provider while dcserver was down, so no same-provider sibling bot can adopt
//! it) or merely RE-ROUTABLE (a `is_expected_cross_bot_skip` failure — a sibling
//! bot owns the channel/agent and recovers the row from the SAME persisted
//! state). The old code did a bare `continue` for BOTH, silently stranding the
//! orphaned row's placeholder until the ~1800s sweeper reaped it.
//!
//! This leaf module owns the orphan-vs-skip decision and the finalize path,
//! keeping the giant `recovery_engine.rs` root unchanged at its call sites.

use std::sync::Arc;

use adk_failure_policy::{Failure, resolve};

// Mirror the discord module's `serenity` alias (the crate-wide convention) so
// `serenity::Http` resolves to the poise re-export, matching the call sites.
use poise::serenity_prelude as serenity;

use crate::services::discord::SharedData;
use crate::services::discord::host_liveness;
use crate::services::discord::inflight::{InflightTurnState, KeyedTeardown};
use crate::services::discord::recovery_paths::restart::dispose_recovery_relay_outcome;
use crate::services::discord::settings::BotChannelRoutingGuardFailure;
use crate::services::platform::tmux::PaneLiveness;
use crate::services::provider::ProviderKind;
use crate::services::provider::session_probe::SessionLiveness;

pub(super) struct RestoreRoute<'a> {
    pub http: &'a Arc<serenity::Http>,
    pub shared: &'a Arc<SharedData>,
    pub settings: &'a super::DiscordBotSettings,
    pub provider: &'a ProviderKind,
}

pub(super) enum Destination {
    Owned(Option<String>),
    Orphan(BotChannelRoutingGuardFailure),
    Sibling(BotChannelRoutingGuardFailure),
}

impl RestoreRoute<'_> {
    pub(super) async fn classify(
        &self,
        state: &InflightTurnState,
        tmux: Option<&str>,
    ) -> Destination {
        let channel = serenity::ChannelId::new(state.channel_id);
        let name = state.channel_name.clone().or_else(|| {
            crate::services::provider::parse_provider_and_channel_from_tmux_name(tmux?)
                .map(|(_, name)| name)
        });
        let (allowed, parent) = super::resolve_thread_parent(self.http, channel)
            .await
            .unwrap_or((channel, None));
        match super::validate_bot_channel_routing_with_provider_channel(
            self.settings,
            self.provider,
            allowed,
            name.as_deref(),
            parent.as_deref().or(name.as_deref()),
            false,
        ) {
            Ok(()) => Destination::Owned(name),
            Err(reason) if reason.orphans_inflight_on_restart() => Destination::Orphan(reason),
            Err(reason) => Destination::Sibling(reason),
        }
    }

    pub(super) async fn channel_name(
        &self,
        state: &InflightTurnState,
        tmux: Option<&str>,
        log_skip: bool,
    ) -> Result<Option<String>, ()> {
        match self.classify(state, tmux).await {
            Destination::Owned(name) => return Ok(name),
            Destination::Sibling(reason) => {
                if log_skip {
                    tracing::info!(channel_id = state.channel_id, %reason, "inflight recovery skip");
                }
            }
            Destination::Orphan(reason) => {
                cleanup_routing_orphaned_inflight(
                    self.http,
                    self.shared,
                    self.provider,
                    state,
                    tmux,
                    reason,
                )
                .await
            }
        }
        Err(())
    }
}

/// The disposition guard's `tmux_alive` for an orphaned row, derived from the
/// THREE-state pane probe ([`PaneLiveness`]).
///
/// The two-state `has_live_pane` collapses BOTH "session absent" and "probe
/// failed" to `false`. Feeding that to the destructive disposition matrix would
/// let a transient tmux `ProbeError` masquerade as death and budget-clear a LIVE
/// re-bound pane after transient terminal-notice failures — a data-loss
/// regression worse than the orphan it fixes. Per the `PaneLiveness` contract a
/// `ProbeError` is NOT proof of death: only a DEFINITIVE `DeadOrAbsent` pane may
/// permit the force-clear path; `Live` and `ProbeError` both preserve (the same
/// conservative direction the rest of the recovery code uses for unknown
/// liveness).
fn routing_orphan_pane_alive(liveness: PaneLiveness) -> bool {
    !matches!(liveness, PaneLiveness::DeadOrAbsent)
}

/// The disposition's `tmux_alive`, or `None` when the row is left as stored: another host, or
/// a tmux-confirmed dead pane whose stored rows the host guard keeps. A row naming no session
/// was never probed, so it reads as a failed probe, never as a dead pane.
async fn routing_orphan_tmux_alive(
    shared: &SharedData,
    provider: &ProviderKind,
    state: &InflightTurnState,
    tmux_session_name: Option<&str>,
) -> Option<bool> {
    let Some(name) = tmux_session_name else {
        warn_unproved(state.channel_id, "pane_not_named");
        return Some(routing_orphan_pane_alive(PaneLiveness::ProbeError));
    };
    let liveness = host_liveness::observe_liveness(name, Some(state));
    if liveness == SessionLiveness::Unknown {
        warn_unproved(state.channel_id, "pane_liveness_unknown");
        return None;
    }
    if routing_orphan_pane_alive(host_liveness::as_pane_liveness(liveness)) {
        return Some(true);
    }
    let caller = "recovery_routing_orphaned";
    let gate = host_liveness::tmux_verdict_gate(
        shared,
        provider,
        state.channel_id,
        name,
        liveness,
        caller,
    );
    match gate.await {
        // Watcher-reacquired rows never ran a turn-start row write, and that write is best effort.
        KeyedTeardown::Cleared(_) | KeyedTeardown::RowMissing => Some(false),
        KeyedTeardown::Kept => None,
    }
}

fn warn_unproved(channel_id: u64, reason: &'static str) {
    resolve(Failure::IntegrityUnproved, |alarm| {
        tracing::warn!(
            channel_id,
            reason,
            ?alarm,
            "routing-orphaned row has no trusted pane evidence"
        )
    });
}

/// Finalize a restart-time inflight row whose bot/channel routing CHANGED while
/// dcserver was down (e.g. the channel was re-bound to a different provider).
/// Such a row is genuinely orphaned — no same-provider sibling bot will adopt
/// it. The old behavior was a bare `continue` that stranded the placeholder/row
/// until the ~1800s sweeper reaped it, so the user's in-flight turn was silently
/// lost in the meantime.
///
/// Finalize it the way every other non-recoverable recovery row is handled:
/// deliver the interrupted terminal notice to the placeholder and then finish +
/// clear the durable inflight state via the shared disposition matrix
/// ([`dispose_recovery_relay_outcome`]) — which preserves-and-retries on a
/// transient relay failure (so the user notice is not itself dropped) and
/// force-clears on a permanent failure / exhausted budget.
///
/// The `tmux_alive` fed to that DESTRUCTIVE disposition guard is derived from
/// the THREE-state pane probe ([`routing_orphan_pane_alive`]): a transient tmux
/// `ProbeError` must NOT be mistaken for death, so it preserves the row instead
/// of permitting the budget force-clear that would tear down a live, recoverable
/// re-bound pane.
pub async fn cleanup_routing_orphaned_inflight(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    tmux_session_name: Option<&str>,
    reason: BotChannelRoutingGuardFailure,
) {
    // Only a tmux-confirmed dead pane permits the budget force-clear; a probe error or a
    // missing session name is unmeasured, so the row is kept and re-notified next boot.
    let tmux_alive = routing_orphan_tmux_alive(shared, provider, state, tmux_session_name).await;
    // A kept row is left whole: no restart report clear, notice or disposition.
    let Some(tmux_alive) = tmux_alive else {
        return;
    };
    let retired_dm = reason == BotChannelRoutingGuardFailure::ChannelNotAllowed;
    if retired_dm && (tmux_alive || state.born_in_generation(shared.restart.current_generation)) {
        return;
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::warn!(
        "  [{ts}] 🧹 recovery: inflight routing changed for channel {} ({reason}) — finalizing orphaned turn instead of stranding it for the sweeper (#3869)",
        state.channel_id,
    );
    // A restart report (the restart-report recovery sites) is no longer
    // actionable once the row is being finalized — clear it so a later boot does
    // not re-enter the restart path for a channel this bot no longer routes.
    // Idempotent when none exists.
    (shared.runtime_ports.clear_restart_report_for_orphan)(provider, state.channel_id);
    let outcome = if retired_dm {
        super::RecoveryRelayOutcome::PermanentFailure
    } else {
        let text = super::state_extractors::interrupted_notice(state);
        super::relay_recovery_body_notice(http, shared, provider, state, &text).await
    };
    dispose_recovery_relay_outcome(
        shared,
        provider,
        state,
        outcome,
        tmux_alive,
        "recovery_routing_orphaned",
        "routing_orphaned",
        &state.full_response,
        retired_dm,
    )
    .await;
}

/// #3869 codex-rework regression: the orphaned-row cleanup must derive its
/// DESTRUCTIVE `tmux_alive` disposition guard from the THREE-state pane probe.
/// A transient tmux `ProbeError` is not proof of death, so it must PRESERVE the
/// row (re-notify next boot) rather than let the budget force-clear tear down a
/// live, recoverable re-bound pane — only a DEFINITIVE dead/absent pane permits
/// the clean-up. These tests pin both the pure mapping and its end-to-end effect
/// through the shared disposition matrix, with no http or real tmux.
#[cfg(test)]
mod tests {
    use super::routing_orphan_pane_alive;
    use crate::services::discord::inflight::RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET;
    use crate::services::discord::recovery_paths::shared::{
        RecoveryRelayOutcome, RowDisposition, unrecoverable_relay_disposition,
    };
    use crate::services::platform::tmux::PaneLiveness;

    #[test]
    fn orphan_with_probe_error_is_preserved_while_dead_pane_is_cleaned() {
        // An orphaned row whose terminal notice transiently failed, with the
        // restart relay budget already exhausted: the ONLY thing standing between
        // the row and a destructive force-clear is the `tmux_alive` guard.
        let attempts_at_budget_edge = RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET.saturating_sub(1);

        // ProbeError → tmux_alive=true → PRESERVE (re-notify next boot); never
        // tear down a possibly-live re-bound pane. This is the regression guard.
        assert_eq!(
            unrecoverable_relay_disposition(
                RecoveryRelayOutcome::TransientFailure,
                attempts_at_budget_edge,
                RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET,
                routing_orphan_pane_alive(PaneLiveness::ProbeError),
            ),
            RowDisposition::PreserveAndCount,
            "#3869 codex-rework: a probe-erroring orphan must be preserved, not budget-cleared",
        );

        // Live → tmux_alive=true → never budget-clears, even at/over budget.
        assert_eq!(
            unrecoverable_relay_disposition(
                RecoveryRelayOutcome::TransientFailure,
                RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET,
                RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET,
                routing_orphan_pane_alive(PaneLiveness::Live),
            ),
            RowDisposition::PreserveAndCount,
            "a live pane must never be budget-cleared",
        );

        // DeadOrAbsent → tmux_alive=false → once the relay budget is exhausted,
        // the definitively-dead orphan IS force-cleared (cleaned, not stranded).
        assert_eq!(
            unrecoverable_relay_disposition(
                RecoveryRelayOutcome::TransientFailure,
                attempts_at_budget_edge,
                RECOVERY_RELAY_RESTART_ATTEMPT_BUDGET,
                routing_orphan_pane_alive(PaneLiveness::DeadOrAbsent),
            ),
            RowDisposition::ClearBudgetExhausted,
            "a definitively-dead orphan must be cleaned once the relay budget is exhausted",
        );
    }
}

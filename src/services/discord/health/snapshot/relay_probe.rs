//! Compose the relay verdict and apply its vote to the health snapshot.
//!
//! The expiry these operands can produce surfaces on
//! `DiscordHealthSnapshot::expired_relay_ledgers`, beside `degraded_reasons`
//! rather than inside it — it must not be silent, but must also not be
//! counted into the degraded axis (that conflation is the saturation #5942
//! reported).
//!
//! An empty vector is NOT the normal steady state; a reader must look at the
//! entry COUNT and `unobserved_for_secs`, never at emptiness. There is no such
//! reader in this repo yet — #5947 tracks adding one or removing the field.

use poise::serenity_prelude::ChannelId;

use crate::services::discord::relay_health::{RelayActiveTurn, RelayHealthSnapshot};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxSnapshot;

use super::super::e2e_cells::E2eCells;
use super::super::reachability::composite::{
    RelayVerdict, RelayVerdictProbe, RelayVerdictReport, RelayVerdictTier, RowlessTurn,
    apply_relay_verdict_polarity, observe_relay_verdict,
};
use super::super::reachability::ledger::{ledger_file_exists, ledger_path};
use super::super::reachability::verdict::ReachabilityUnknownReason;
use super::super::session_enrichment::{ExecutorWitness, SessionEnrichment, TmuxObservationBudget};
use super::super::{HealthRegistry, ProviderEntry};
use super::HealthStatus;
use super::idle_relay_votes::{PendingIdleRelayVote, mailbox_idle};

pub(super) struct RelayPolaritySinks<'a> {
    pub(super) degraded_reasons: &'a mut Vec<String>,
    pub(super) expired_relay_ledgers: &'a mut Vec<String>,
    pub(super) idle_unobserved_relays: &'a mut Vec<String>,
    pub(super) pending_idle_relay_votes: &'a mut Vec<PendingIdleRelayVote>,
    pub(super) status: &'a mut HealthStatus,
}

pub(super) struct ChannelVerdictInput<'a> {
    pub(super) registry: &'a HealthRegistry,
    pub(super) entry: &'a ProviderEntry,
    pub(super) provider_kind: Option<&'a ProviderKind>,
    pub(super) channel: ChannelId,
    pub(super) session: &'a SessionEnrichment,
    pub(super) mailbox: &'a ChannelMailboxSnapshot,
    pub(super) relay_health: &'a RelayHealthSnapshot,
    pub(super) executor_witness: ExecutorWitness,
    pub(super) governs: bool,
}

pub(super) struct ChannelRelayVerdict {
    verdict: RelayVerdict,
    governs: bool,
    idle: bool,
}

impl ChannelRelayVerdict {
    pub(super) fn compose(
        input: ChannelVerdictInput<'_>,
        e2e_cells: &mut E2eCells,
        tmux: &TmuxObservationBudget,
        sinks: &mut RelayPolaritySinks<'_>,
    ) -> Self {
        let ChannelVerdictInput {
            registry,
            entry,
            provider_kind,
            channel,
            session,
            mailbox,
            relay_health,
            executor_witness,
            governs,
        } = input;
        // The row's output path is only a divergence operand. The verdict never tails it.
        let operands = relay_verdict_probe_operands(
            executor_witness,
            relay_health,
            registry.started_at_unix(),
        );
        let verdict = observe_relay_verdict(RelayVerdictProbe {
            provider: provider_kind,
            channel_id: channel.get(),
            row_output_path: session
                .inflight
                .as_ref()
                .and_then(|state| state.output_path.as_deref()),
            registry_output_path: session.watcher_output_path.as_deref(),
            pane_idle_confirmed: operands.pane_idle_confirmed,
            rowless_turn: operands.rowless_turn,
            placeholder_present: operands.placeholder_present,
            executor: operands.executor,
            now_epoch_ms: operands.now_epoch_ms,
            process_started_at_epoch_ms: operands.process_started_at_epoch_ms,
        });
        let cell = e2e_cells.contains(channel);
        if governs && cell && !verdict.permits_health() && !verdict.abstains_from_health_polarity()
        {
            e2e_cells.record_relay_alarm(channel, verdict.label());
        }
        let governs = governs && !cell;
        if governs
            && verdict.decided_by() == RelayVerdictTier::InBand
            && verdict.in_band().unknown_reason() == Some(ReachabilityUnknownReason::NeverObserved)
            && session.inflight_absence_confirmed
            && !session.watcher_attached
            && executor_witness == ExecutorWitness::Absent
            && matches!(relay_health.active_turn, RelayActiveTurn::None)
            && mailbox_idle(mailbox)
            && let Some(provider_kind) = provider_kind
        {
            let owners = entry
                .shared
                .tmux_watchers
                .authoritative_session_bindings(channel);
            if owners.is_empty()
                && entry
                    .shared
                    .tmux_watchers
                    .channel_binding(&channel)
                    .is_none()
            {
                sinks.idle_unobserved_relays.push(format!(
                    "relay_verdict_{}_{}_{channel}",
                    verdict.label(),
                    entry.name
                ));
                return Self {
                    verdict,
                    governs,
                    idle: true,
                };
            }
            if !owners.is_empty()
                && let Some(path) = ledger_path(provider_kind, channel.get())
            {
                sinks
                    .pending_idle_relay_votes
                    .push(PendingIdleRelayVote::new(
                        entry,
                        provider_kind.clone(),
                        channel,
                        owners,
                        path,
                        tmux,
                    ));
            }
        }
        apply_relay_verdict_polarity(
            governs,
            &verdict,
            &entry.name,
            channel.get(),
            sinks.degraded_reasons,
            sinks.expired_relay_ledgers,
            sinks.status,
        );
        Self {
            verdict,
            governs,
            idle: false,
        }
    }

    pub(super) fn report(&self) -> RelayVerdictReport {
        let mut report = RelayVerdictReport::of(&self.verdict, self.governs);
        report.health_polarity_abstained |= self.idle;
        report
    }
}

pub(super) struct RelayVerdictProbeOperands {
    pub(super) pane_idle_confirmed: bool,
    pub(super) rowless_turn: RowlessTurn,
    pub(super) placeholder_present: bool,
    /// #5942: three-valued execution-owner witness for the ledger TTL. Derived
    /// from the SAME observation `pane_idle_confirmed` is, so the two cannot
    /// disagree about whether a session was seen.
    pub(super) executor: ExecutorWitness,
    pub(super) now_epoch_ms: u64,
    pub(super) process_started_at_epoch_ms: u64,
}

/// Preserve the reachability probe's three-valued tail evidence. A missing
/// `unread_bytes` is not a proven drained tail for a row-backed turn; only the
/// separately witnessed rowless case may use pane-idle as positive evidence.
/// Do not collapse this to `unwrap_or(0) == 0`: the unmeasured-tail mutation is
/// pinned by `call_site_withholds_the_pane_idle_witness_for_an_unmeasured_tail`.
pub(super) fn reachability_ledger_operand_exists(provider: &ProviderKind, channel_id: u64) -> bool {
    ledger_path(provider, channel_id)
        .as_deref()
        .is_some_and(ledger_file_exists)
}

pub(super) fn relay_verdict_probe_operands(
    executor: ExecutorWitness,
    relay_health: &RelayHealthSnapshot,
    process_started_at_unix: i64,
) -> RelayVerdictProbeOperands {
    // #5942 r3 (P1-B): `Present` ONLY. `pane_idle_confirmed` is 4987 §-1.4's
    // second incarnation-alive witness, so widening this to "not Absent" would
    // let `Unwitnessed` — "we could not check" — satisfy the alive gate and
    // compose to `Reachable`. §7.2 forbids exactly that reading, and §1.5 names
    // it the root defect of the predecessor design. Pinned by
    // `an_unwitnessed_executor_never_confirms_the_pane_idle_witness`.
    let pane_alive = matches!(executor, ExecutorWitness::Present);
    RelayVerdictProbeOperands {
        pane_idle_confirmed: pane_alive
            && matches!(relay_health.active_turn, RelayActiveTurn::None)
            && relay_health.idle_witness_tail_is_not_waiting(),
        rowless_turn: RowlessTurn::of(relay_health),
        executor,
        placeholder_present: relay_health.pending_discord_callback_msg_id.is_some(),
        now_epoch_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        process_started_at_epoch_ms: process_started_at_unix.max(0).saturating_mul(1_000) as u64,
    }
}

/// Channels whose TUI output O owns here. O posts their body, so no Legacy receipt covers it and
/// the composed verdict must not set health; O's own `tui_o:*` alarms answer for them.
pub(super) fn o_owned_output_channels() -> std::collections::BTreeSet<u64> {
    crate::services::tui_o::cutover::boot_ownership()
        .into_iter()
        .filter(|(_, _, candidate)| candidate.as_ref().is_some_and(|c| c.peek().owned()))
        .map(|(channel, _, _)| channel)
        .collect()
}

/// The detail path's execution-owner witness (#5942).
///
/// The two health paths intentionally do NOT share a probe — they ask
/// different questions:
///
/// * AGGREGATE (`build_health_snapshot_with_options`) probes
///   `tmux::session_presence` — "does the session exist" — because its
///   derived `tmux_present` bool has consumers across `super` and stall
///   recovery that #5942 does not change;
/// * DETAIL probes `tmux::pane_liveness` — "does the session have a live
///   pane" — matching what `tmux_session_alive` has always published.
///
/// Both share one property the ledger TTL relies on: a probe that could not
/// answer yields [`ExecutorWitness::Unwitnessed`] and therefore cannot expire
/// anything (`PaneLiveness::ProbeError` → `None`; `SessionPresence::ProbeFailed`
/// → `Unwitnessed` in `witness_tmux_session_within`).
///
/// They diverge in three places, pinned by
/// `the_two_health_paths_agree_inside_the_probe_and_diverge_on_the_wedge_the_budget_and_the_blank_name`:
///
/// * dead-pane wedge (session exists, only dead panes) — aggregate reads
///   `Present` (blocks expiry), detail reads `Absent` (would expire);
/// * shared probe budget — only the aggregate path is charged against it, so
///   an exhausted budget withholds only the aggregate witness;
/// * blank session name — `tmux::session_presence` rejects it as
///   `ProbeFailed` → `Unwitnessed`; `tmux::pane_liveness` rejects it as
///   `DeadOrAbsent` → `Some(false)` → `Absent` here.
///
/// The first two err safe: the aggregate path decides `/api/health`'s `ok`
/// and there it refuses to expire. The blank-name divergence is harmless for
/// a different reason — the detail path publishes no expiry, it only
/// abstains from the warrant.
///
/// `(None, None)` is a positive absence, not a probe fault:
/// `probe_tmux_session_alive` returns `None` without probing when there is no
/// session name, matching the aggregate path's rule for the same situation.
pub(super) fn detail_executor_witness(
    tmux_session_alive: Option<bool>,
    tmux_session: Option<&str>,
) -> ExecutorWitness {
    match (tmux_session_alive, tmux_session) {
        (Some(true), _) => ExecutorWitness::Present,
        (Some(false), _) | (None, None) => ExecutorWitness::Absent,
        (None, Some(_)) => ExecutorWitness::Unwitnessed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::discord::relay_health::{RelayStallClassifier, RelayStallState};

    /// The 2026-09-18 adk-dash-cc capture: token held, no inflight row, the
    /// pairing reconfirmed, three messages queued behind it.
    fn rowless_capture(turn_age_secs: Option<u64>) -> RelayHealthSnapshot {
        RelayHealthSnapshot {
            active_turn: RelayActiveTurn::Foreground,
            tmux_alive: Some(true),
            watcher_attached: true,
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(1_550_401_623_417_950_271),
            mailbox_turn_started_at_ms: Some(1_000_000),
            mailbox_turn_age_secs: turn_age_secs,
            queue_depth: 3,
            unpaired_active_token_reconfirmed: true,
            ..RelayHealthSnapshot::test_snapshot()
        }
    }

    /// Health stops vouching for a rowless turn at 60 s while the stall
    /// classifier still waits 600 s to call it stuck. Literal ages, so moving
    /// either threshold — or re-tying one to the other — turns this red.
    #[test]
    fn health_grace_and_stall_threshold_for_a_rowless_turn_move_independently() {
        for (age, reachability, stalled) in [
            (0, RowlessTurn::WithinGrace, false),
            (59, RowlessTurn::WithinGrace, false),
            (60, RowlessTurn::OutlivedGrace, false),
            (599, RowlessTurn::OutlivedGrace, false),
            (600, RowlessTurn::OutlivedGrace, true),
            (738, RowlessTurn::OutlivedGrace, true),
        ] {
            let capture = rowless_capture(Some(age));
            assert_eq!(
                relay_verdict_probe_operands(ExecutorWitness::Present, &capture, 1).rowless_turn,
                reachability,
                "turn age {age}s"
            );
            assert_eq!(
                RelayStallClassifier::classify(&capture) == RelayStallState::UnpairedActiveToken,
                stalled,
                "stall classification at turn age {age}s"
            );
        }

        assert_eq!(
            RowlessTurn::of(&rowless_capture(None)),
            RowlessTurn::OutlivedGrace,
            "an unreadable turn age must not be read as inside the grace"
        );
        let unconfirmed = RelayHealthSnapshot {
            unpaired_active_token_reconfirmed: false,
            ..rowless_capture(Some(738))
        };
        assert_eq!(
            RowlessTurn::of(&unconfirmed),
            RowlessTurn::None,
            "an unreconfirmed pairing is not a rowless turn at any age"
        );
        // Snapshots are built freely outside the producer, so the reader holds
        // token-without-row itself rather than trusting the reconfirmation.
        for (label, snapshot) in [
            (
                "no token",
                RelayHealthSnapshot {
                    mailbox_has_cancel_token: false,
                    ..rowless_capture(Some(738))
                },
            ),
            (
                "row present",
                RelayHealthSnapshot {
                    bridge_inflight_present: true,
                    ..rowless_capture(Some(738))
                },
            ),
        ] {
            assert_eq!(RowlessTurn::of(&snapshot), RowlessTurn::None, "{label}");
        }
    }
}

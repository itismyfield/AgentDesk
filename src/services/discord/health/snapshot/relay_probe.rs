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
    RelayVerdict, RelayVerdictProbe, RelayVerdictReport, RelayVerdictTier,
    apply_relay_verdict_polarity, observe_relay_verdict,
};
use super::super::reachability::ledger::{ledger_file_exists, ledger_path};
use super::super::reachability::verdict::ReachabilityUnknownReason;
use super::super::session_enrichment::{ExecutorWitness, SessionEnrichment};
use super::super::{HealthRegistry, ProviderEntry};
use super::HealthStatus;

fn mailbox_idle(mailbox: &ChannelMailboxSnapshot) -> bool {
    !mailbox.holds_input()
        && mailbox.pending_user_dispatch.is_none()
        && mailbox.cancel_token.is_none()
        && mailbox.active_request_owner.is_none()
        && mailbox.recovery_started_at.is_none()
}

pub(super) struct RelayPolaritySinks<'a> {
    pub(super) degraded_reasons: &'a mut Vec<String>,
    pub(super) expired_relay_ledgers: &'a mut Vec<String>,
    pub(super) idle_unobserved_relays: &'a mut Vec<String>,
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
            governs,
        } = input;
        let owner_unrecorded = provider_kind.is_some()
            && !session.bridge_active
            && !session.attached
            && session.tmux_session.is_none()
            && mailbox_idle(mailbox)
            && entry
                .shared
                .tmux_watchers
                .authoritative_session_bindings(channel)
                .is_empty();
        let executor_witness = if owner_unrecorded {
            ExecutorWitness::Absent
        } else {
            ExecutorWitness::Unwitnessed
        };
        // The row's output path is only a divergence operand. The verdict never tails it.
        let operands = relay_verdict_probe_operands(
            executor_witness,
            relay_health,
            registry.started_at_unix(),
        );
        let verdict = observe_relay_verdict(RelayVerdictProbe {
            provider: provider_kind,
            channel_id: channel.get(),
            row_output_path: None,
            registry_output_path: session.watcher_output_path.as_deref(),
            pane_idle_confirmed: operands.pane_idle_confirmed,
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
        let operational = governs && !cell;
        let idle = operational
            && verdict.decided_by() == RelayVerdictTier::InBand
            && verdict.in_band().unknown_reason() == Some(ReachabilityUnknownReason::NeverObserved)
            && owner_unrecorded;
        let governs = operational && !matches!(provider_kind, Some(ProviderKind::Antigravity));
        if idle {
            sinks.idle_unobserved_relays.push(format!(
                "relay_verdict_{}_{}_{channel}",
                verdict.label(),
                entry.name
            ));
        } else {
            apply_relay_verdict_polarity(
                governs,
                &verdict,
                &entry.name,
                channel.get(),
                sinks.degraded_reasons,
                sinks.expired_relay_ledgers,
                sinks.status,
            );
        }
        Self {
            verdict,
            governs,
            idle,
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
    pub(super) placeholder_present: bool,
    /// #5942: three-valued execution-owner witness for the ledger TTL. Derived
    /// from the SAME observation `pane_idle_confirmed` is, so the two cannot
    /// disagree about whether a session was seen.
    pub(super) executor: ExecutorWitness,
    pub(super) now_epoch_ms: u64,
    pub(super) process_started_at_epoch_ms: u64,
}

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

// The watcher-state endpoint still takes the execution observation used by relay recovery.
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

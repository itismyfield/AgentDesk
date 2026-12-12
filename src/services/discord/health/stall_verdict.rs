//! #4254 W0: side-effect-free stall classification for shadow telemetry.
//!
//! This module is deliberately not consulted by recovery. It translates the
//! signals the stall watchdog already observes into a parallel verdict so W2
//! can be gated on incident data before any verdict becomes authoritative.

use std::fmt;

use poise::serenity_prelude::ChannelId;
use serde::Serialize;

use super::session_enrichment::SessionEnrichment;
use super::snapshot::WatcherStateSnapshot;
use crate::services::discord::relay_health::{RelayActiveTurn, RelayHealthSnapshot};
use crate::services::provider::ProviderKind;

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub(super) enum StallVerdict {
        ProducerLive => "producer_live",
        ControlPlaneDesync => "control_plane_desync",
        ProducerDead => "producer_dead",
        DeliveredIdle => "delivered_idle",
    }
    pub(super) const fn as_str(self) -> &'static str
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StallSignalSnapshot {
    pub(super) producer_activity_recent: bool,
    pub(super) frontier_advanced_recently: bool,
    pub(super) desynced: bool,
    pub(super) mailbox_cancel_token_present: bool,
    pub(super) active_turn: RelayActiveTurn,
    pub(super) watcher_attached: bool,
    pub(super) watcher_owns_live_relay: Option<bool>,
    pub(super) producer_known_dead: bool,
    pub(super) delivery_committed: bool,
    pub(super) idle: bool,
    pub(super) restart_grace_active: bool,
}

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(super) enum StallVerdictReason {
        DeliveryCommitted => "delivery_committed",
        Idle => "idle",
        ProducerActivityRecent => "producer_activity_recent",
        FrontierAdvancedRecently => "frontier_advanced_recently",
        RestartGraceActive => "restart_grace_active",
        Desynced => "desynced",
        MailboxCancelTokenPresent => "mailbox_cancel_token_present",
        PhantomAttached => "phantom_attached",
        WatcherLiveRelayOwnershipUnknown => "watcher_live_relay_ownership_unknown",
        ProducerKnownDead => "producer_known_dead",
        NoPositiveLiveness => "no_positive_liveness",
    }
    const fn as_str(self) -> &'static str
);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct StallVerdictAssessment {
    pub(super) verdict: StallVerdict,
    pub(super) reasons: Vec<StallVerdictReason>,
}

impl StallVerdictAssessment {
    fn new(verdict: StallVerdict, reasons: Vec<StallVerdictReason>) -> Self {
        Self { verdict, reasons }
    }

    fn reason_codes_csv(&self) -> String {
        self.reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Pure classifier. Only an affirmative current-turn death signal may produce
/// `ProducerDead`; silence, elapsed time, restart grace, and lack of positive
/// evidence remain control-plane uncertainty.
pub(super) fn classify_stall(signals: StallSignalSnapshot) -> StallVerdictAssessment {
    if signals.delivery_committed && signals.idle {
        return StallVerdictAssessment::new(
            StallVerdict::DeliveredIdle,
            vec![
                StallVerdictReason::DeliveryCommitted,
                StallVerdictReason::Idle,
            ],
        );
    }

    let phantom_attached =
        signals.watcher_attached && matches!(signals.watcher_owns_live_relay, Some(false));
    let ownership_unknown = signals.watcher_attached && signals.watcher_owns_live_relay.is_none();
    let pretripped_token = signals.mailbox_cancel_token_present
        && matches!(signals.active_turn, RelayActiveTurn::None);
    if signals.producer_known_dead {
        let mut reasons = vec![StallVerdictReason::ProducerKnownDead];
        if ownership_unknown {
            reasons.push(StallVerdictReason::WatcherLiveRelayOwnershipUnknown);
        }
        return StallVerdictAssessment::new(StallVerdict::ProducerDead, reasons);
    }

    let mut control_plane_reasons = Vec::new();
    if signals.restart_grace_active {
        control_plane_reasons.push(StallVerdictReason::RestartGraceActive);
    }
    if signals.desynced {
        control_plane_reasons.push(StallVerdictReason::Desynced);
    }
    if phantom_attached {
        control_plane_reasons.push(StallVerdictReason::PhantomAttached);
    }
    if pretripped_token {
        control_plane_reasons.push(StallVerdictReason::MailboxCancelTokenPresent);
    }
    if !control_plane_reasons.is_empty() {
        if signals.producer_activity_recent {
            control_plane_reasons.push(StallVerdictReason::ProducerActivityRecent);
        }
        if signals.frontier_advanced_recently {
            control_plane_reasons.push(StallVerdictReason::FrontierAdvancedRecently);
        }
        if ownership_unknown {
            control_plane_reasons.push(StallVerdictReason::WatcherLiveRelayOwnershipUnknown);
        }
        return StallVerdictAssessment::new(
            StallVerdict::ControlPlaneDesync,
            control_plane_reasons,
        );
    }

    let mut live_reasons = Vec::new();
    if signals.producer_activity_recent {
        live_reasons.push(StallVerdictReason::ProducerActivityRecent);
    }
    if signals.frontier_advanced_recently {
        live_reasons.push(StallVerdictReason::FrontierAdvancedRecently);
    }
    if ownership_unknown {
        live_reasons.push(StallVerdictReason::WatcherLiveRelayOwnershipUnknown);
    }
    if signals.producer_activity_recent {
        return StallVerdictAssessment::new(StallVerdict::ProducerLive, live_reasons);
    }

    let mut reasons = vec![StallVerdictReason::NoPositiveLiveness];
    if signals.frontier_advanced_recently {
        reasons.push(StallVerdictReason::FrontierAdvancedRecently);
    }
    if ownership_unknown {
        reasons.push(StallVerdictReason::WatcherLiveRelayOwnershipUnknown);
    }
    StallVerdictAssessment::new(StallVerdict::ControlPlaneDesync, reasons)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SignalParseError {
    field: &'static str,
}

impl fmt::Display for SignalParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid {} timestamp", self.field)
    }
}

fn recent_local_timestamp(
    raw: Option<&str>,
    field: &'static str,
    now_unix_secs: i64,
    freshness_secs: u64,
) -> Result<bool, SignalParseError> {
    let Some(raw) = raw else {
        return Ok(false);
    };
    let timestamp = crate::services::discord::inflight::parse_updated_at_unix(raw)
        .ok_or(SignalParseError { field })?;
    Ok(now_unix_secs.saturating_sub(timestamp).max(0) as u64 <= freshness_secs)
}

fn recent_unix_millis(timestamp_ms: Option<i64>, now_unix_secs: i64, freshness_secs: u64) -> bool {
    timestamp_ms.is_some_and(|timestamp_ms| {
        let now_ms = now_unix_secs.saturating_mul(1000);
        now_ms.saturating_sub(timestamp_ms).max(0) as u64 <= freshness_secs.saturating_mul(1000)
    })
}

/// Adapter for the existing watchdog judgment logs. Producer progress comes
/// only from the evidence already computed for the existing decision; watcher
/// polling is consumer liveness and is deliberately excluded.
fn classify_existing_judgment_lossy(
    snapshot: &WatcherStateSnapshot,
    decision: Option<&super::stall_liveness::StallWatchdogLivenessDecision>,
    freshness_secs: u64,
    restart_grace_active: bool,
) -> Option<StallVerdictAssessment> {
    let progress = decision.map(|decision| decision.evidence.composite_progress(freshness_secs));
    classify_runtime_signals_lossy(
        &snapshot.relay_health,
        snapshot.attached,
        snapshot.inflight_state_present,
        snapshot.inflight_terminal_delivery_committed,
        progress.is_some_and(|progress| progress.source_recent),
        progress.is_some_and(|progress| progress.delivery_recent),
        restart_grace_active,
        snapshot.desynced,
    )
}

pub(super) fn restart_grace_active(
    inflight_state_present: bool,
    now_unix_secs: i64,
    boot_unix_secs: i64,
) -> bool {
    inflight_state_present
        && now_unix_secs >= boot_unix_secs
        && (now_unix_secs.saturating_sub(boot_unix_secs) as u64)
            < super::recovery::STALL_WATCHDOG_THRESHOLD_SECS
}

pub(super) fn classify_health_snapshot_lossy(
    provider: Option<&ProviderKind>,
    channel_id: ChannelId,
    session: &SessionEnrichment,
    relay: &RelayHealthSnapshot,
    boot_unix_secs: i64,
) -> Option<StallVerdict> {
    classify_health_snapshot_at_lossy(
        provider,
        channel_id,
        session,
        relay,
        chrono::Utc::now().timestamp(),
        boot_unix_secs,
    )
    .map(|assessment| assessment.verdict)
}

fn classify_health_snapshot_at_lossy(
    provider: Option<&ProviderKind>,
    channel_id: ChannelId,
    session: &SessionEnrichment,
    relay: &RelayHealthSnapshot,
    now_unix_secs: i64,
    boot_unix_secs: i64,
) -> Option<StallVerdictAssessment> {
    let provider = provider?;
    let desynced = relay.desynced;
    if !classification_is_applicable(
        relay,
        session.attached,
        session.inflight_state_present,
        session.inflight_terminal_delivery_committed(),
        desynced,
    ) {
        return None;
    }

    let producer_activity_recent = match recent_local_timestamp(
        session
            .inflight
            .as_ref()
            .map(|state| state.updated_at.as_str()),
        "inflight_updated_at",
        now_unix_secs,
        super::stall_liveness::STALL_WATCHDOG_POSITIVE_LIVENESS_SECS,
    ) {
        Ok(recent) => recent,
        Err(error) => {
            tracing::warn!(
                event = "stall_shadow_verdict_signal_error",
                provider = provider.as_str(),
                channel_id = channel_id.get(),
                error = %error,
                "STALL-WATCHDOG shadow verdict signal parse failed; ignoring telemetry"
            );
            return None;
        }
    };
    let frontier_advanced_recently = recent_unix_millis(
        relay.last_relay_ts_ms,
        now_unix_secs,
        super::stall_liveness::STALL_WATCHDOG_POSITIVE_LIVENESS_SECS,
    );
    let restart_grace_active = restart_grace_active(
        session.inflight_state_present,
        now_unix_secs,
        boot_unix_secs,
    );
    classify_runtime_signals_lossy(
        relay,
        session.attached,
        session.inflight_state_present,
        session.inflight_terminal_delivery_committed(),
        producer_activity_recent,
        frontier_advanced_recently,
        restart_grace_active,
        desynced,
    )
}

fn classification_is_applicable(
    relay: &RelayHealthSnapshot,
    channel_session_attached: bool,
    inflight_state_present: bool,
    delivery_committed: bool,
    desynced: bool,
) -> bool {
    inflight_state_present
        || delivery_committed
        || desynced
        || relay.mailbox_has_cancel_token
        || channel_session_attached
        || relay.watcher_attached
}

#[allow(clippy::too_many_arguments)]
fn classify_runtime_signals_lossy(
    relay: &RelayHealthSnapshot,
    channel_session_attached: bool,
    inflight_state_present: bool,
    delivery_committed: bool,
    producer_activity_recent: bool,
    frontier_advanced_recently: bool,
    restart_grace_active: bool,
    desynced: bool,
) -> Option<StallVerdictAssessment> {
    if !classification_is_applicable(
        relay,
        channel_session_attached,
        inflight_state_present,
        delivery_committed,
        desynced,
    ) {
        return None;
    }

    // An inflight row is storage evidence, not by itself a live relay. The
    // production snapshot deliberately reports `active_turn = None` for idle
    // rebind-origin and ownerless external-input rows, and a terminal-committed
    // row is completed even if its lingering snapshot still says Foreground.
    // Only a genuinely active, uncommitted turn makes the ownership bool
    // authoritative; otherwise preserve unknown instead of inventing a
    // phantom-attached contradiction from an idle row.
    let live_relay_present = inflight_state_present
        && !delivery_committed
        && !matches!(relay.active_turn, RelayActiveTurn::None);
    let active_turn = if live_relay_present {
        relay.active_turn
    } else {
        RelayActiveTurn::None
    };
    let idle = !relay.mailbox_has_cancel_token && matches!(active_turn, RelayActiveTurn::None);
    let watcher_owns_live_relay = live_relay_present.then_some(relay.watcher_owns_live_relay);

    Some(classify_stall(StallSignalSnapshot {
        producer_activity_recent,
        frontier_advanced_recently,
        desynced,
        mailbox_cancel_token_present: relay.mailbox_has_cancel_token,
        active_turn,
        watcher_attached: relay.watcher_attached,
        watcher_owns_live_relay,
        producer_known_dead: live_relay_present
            && !desynced
            && relay.tmux_session.is_some()
            && relay.tmux_alive == Some(false),
        delivery_committed,
        idle,
        restart_grace_active,
    }))
}

pub(super) fn classification_log_fields(
    assessment: Option<&StallVerdictAssessment>,
) -> (&'static str, String) {
    let shadow_verdict = assessment
        .map(|assessment| assessment.verdict.as_str())
        .unwrap_or("unavailable");
    let shadow_reasons = assessment
        .map(StallVerdictAssessment::reason_codes_csv)
        .unwrap_or_else(|| "none".to_string());
    (shadow_verdict, shadow_reasons)
}

pub(super) fn judgment_log_fields(
    snapshot: &WatcherStateSnapshot,
    decision: Option<&super::stall_liveness::StallWatchdogLivenessDecision>,
    freshness_secs: u64,
    restart_grace_active: bool,
) -> (&'static str, String) {
    let assessment =
        classify_existing_judgment_lossy(snapshot, decision, freshness_secs, restart_grace_active);
    classification_log_fields(assessment.as_ref())
}

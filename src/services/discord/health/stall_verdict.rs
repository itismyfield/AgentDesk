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

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StallVerdict {
    ProducerLive,
    ControlPlaneDesync,
    ProducerDead,
    DeliveredIdle,
}

impl StallVerdict {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::ProducerLive => "producer_live",
            Self::ControlPlaneDesync => "control_plane_desync",
            Self::ProducerDead => "producer_dead",
            Self::DeliveredIdle => "delivered_idle",
        }
    }
}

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum StallVerdictReason {
    DeliveryCommitted,
    Idle,
    ProducerActivityRecent,
    FrontierAdvancedRecently,
    RestartGraceActive,
    Desynced,
    MailboxCancelTokenPresent,
    PhantomAttached,
    WatcherLiveRelayOwnershipUnknown,
    ProducerKnownDead,
    NoPositiveLiveness,
}

impl StallVerdictReason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::DeliveryCommitted => "delivery_committed",
            Self::Idle => "idle",
            Self::ProducerActivityRecent => "producer_activity_recent",
            Self::FrontierAdvancedRecently => "frontier_advanced_recently",
            Self::RestartGraceActive => "restart_grace_active",
            Self::Desynced => "desynced",
            Self::MailboxCancelTokenPresent => "mailbox_cancel_token_present",
            Self::PhantomAttached => "phantom_attached",
            Self::WatcherLiveRelayOwnershipUnknown => "watcher_live_relay_ownership_unknown",
            Self::ProducerKnownDead => "producer_known_dead",
            Self::NoPositiveLiveness => "no_positive_liveness",
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::super::mailbox::MailboxHealthSnapshot;
    use super::*;
    // #5071 T4-B6: `health::reachability` is `#[cfg(unix)]`, and so is the
    // `MailboxHealthSnapshot::reachability` field these build. Windows keeps the
    // pre-B6 detail entry, which carried no composed verdict to assert on.
    #[cfg(unix)]
    use crate::services::discord::health::reachability::composite::{
        RelayVerdictReport, compose_relay_verdict,
    };
    #[cfg(unix)]
    use crate::services::discord::health::reachability::external_verdict::ExternalRelayVerdict;
    #[cfg(unix)]
    use crate::services::discord::health::reachability::verdict::{
        ReachabilityUnknownReason, ReachabilityVerdict,
    };
    use crate::services::discord::inflight::InflightTurnState;
    use crate::services::discord::relay_health::{
        CoordFrontierObservation, DurableFrontierObservation, FrontierProvenance,
        FrontierProvenanceReport, RelayStallState,
    };

    const FIXTURE_UPDATED_AT: &str = "2026-07-11 12:00:00";

    fn fixture_updated_at_unix() -> i64 {
        crate::services::discord::inflight::parse_updated_at_unix(FIXTURE_UPDATED_AT)
            .expect("fixture timestamp")
    }

    fn relay_fixture() -> RelayHealthSnapshot {
        RelayHealthSnapshot {
            provider: ProviderKind::Codex.as_str().to_string(),
            channel_id: 42,
            active_turn: RelayActiveTurn::Foreground,
            tmux_session: Some("AgentDesk-codex-fixture".to_string()),
            tmux_alive: Some(true),
            watcher_attached: true,
            watcher_attached_stale: false,
            watcher_owner_channel_id: Some(42),
            watcher_owns_live_relay: true,
            bridge_inflight_present: true,
            bridge_current_msg_id: Some(9002),
            mailbox_has_cancel_token: true,
            mailbox_active_user_msg_id: Some(9001),
            mailbox_turn_started_at_ms: None,
            mailbox_turn_age_secs: None,
            queue_depth: 0,
            pending_discord_callback_msg_id: Some(9002),
            pending_thread_proof: false,
            parent_channel_id: None,
            thread_channel_id: None,
            last_relay_ts_ms: None,
            last_relay_age_secs: None,
            last_outbound_activity_ms: None,
            last_capture_offset: Some(20),
            last_relay_offset: 10,
            unread_bytes: Some(10),
            desynced: true,
            stale_thread_proof: false,
            unpaired_active_token_reconfirmed: false,
        }
    }

    fn inflight_fixture(updated_at: &str) -> InflightTurnState {
        serde_json::from_value(serde_json::json!({
            "version": 9,
            "provider": "codex",
            "channel_id": 42,
            "channel_name": "fixture",
            "request_owner_user_id": 1,
            "user_msg_id": 9001,
            "current_msg_id": 9002,
            "current_msg_len": 0,
            "user_text": "fixture",
            "source": "text",
            "session_id": "session",
            "tmux_session_name": "AgentDesk-codex-fixture",
            "output_path": "/tmp/stall-verdict-fixture.jsonl",
            "input_fifo_path": null,
            "last_offset": 10,
            "full_response": "",
            "response_sent_offset": 0,
            "started_at": FIXTURE_UPDATED_AT,
            "updated_at": updated_at,
            "watcher_owns_live_relay": true
        }))
        .expect("deserialize raw inflight fixture")
    }

    fn session_fixture(updated_at: Option<&str>, attached: bool) -> SessionEnrichment {
        let inflight = updated_at.map(inflight_fixture);
        SessionEnrichment {
            tail_observation: Default::default(),
            inflight,
            attached,
            watcher_attached: attached,
            watcher_attached_stale: false,
            has_relay_coord: attached,
            watcher_owner_channel_id: attached.then_some(42),
            // #5071 T4-B0: an attached fixture's watcher tails the same
            // transcript the in-flight row names, which is the non-diverged
            // shape every assertion in this suite already assumes.
            watcher_output_path: attached
                .then(|| "/tmp/stall-verdict-fixture.jsonl".to_string()),
            tmux_session: attached.then(|| "AgentDesk-codex-fixture".to_string()),
            inflight_state_present: updated_at.is_some(),
            #[cfg(unix)]
            inflight_absence_confirmed: false,
            #[cfg(unix)]
            owned_executors_absent: false,
            tmux_session_mismatch: false,
            last_relay_offset: 10,
            last_relay_ts_ms: 0,
            reconnect_count: 0,
            last_capture_offset: Some(20),
            capture_coordinate: crate::services::discord::health::liveness_authority::CaptureCoordinateObservation {
                offset: Some(20),
                path_hash: 0,
                file_id: None,
                status: crate::services::discord::health::liveness_authority::CoordinateStatus::Observed,
            },
            unread_bytes: Some(10),
            relay_stale: true,
            capture_lagged: false,
            // #5071 relay-tail S1 (I-4): an attached fixture's coordinate has
            // advanced to the same offset the fields above report. Descriptive
            // only — no predicate in this suite reads it.
            frontier_provenance: FrontierProvenance::observe(
                CoordFrontierObservation::Advanced { offset: 10 },
                DurableFrontierObservation::RowAbsent,
            ),
        }
    }

    #[test]
    fn raw_health_incident_4423_signals_are_control_plane_desync() {
        let freshness = super::super::stall_liveness::STALL_WATCHDOG_POSITIVE_LIVENESS_SECS;
        let now = fixture_updated_at_unix() + freshness as i64 + 10;
        let mut session = session_fixture(Some(FIXTURE_UPDATED_AT), true);
        if let Some(inflight) = session.inflight.as_mut() {
            inflight.watcher_owns_live_relay = false;
        }
        session.capture_lagged = false;
        let mut relay = relay_fixture();
        relay.desynced = false;
        relay.watcher_attached = true;
        relay.watcher_attached_stale = false;
        relay.watcher_owns_live_relay = false;
        relay.mailbox_has_cancel_token = true;
        relay.tmux_alive = Some(true);
        relay.last_relay_ts_ms = None;

        let assessment = classify_health_snapshot_at_lossy(
            Some(&ProviderKind::Codex),
            ChannelId::new(42),
            &session,
            &relay,
            now,
            now - super::super::recovery::STALL_WATCHDOG_THRESHOLD_SECS as i64 - 1,
        )
        .expect("applicable #4423 fixture");

        assert_eq!(assessment.verdict, StallVerdict::ControlPlaneDesync);
        assert_eq!(
            assessment.reasons,
            vec![StallVerdictReason::PhantomAttached]
        );
    }

    #[test]
    fn raw_health_terminal_committed_lingering_inflight_is_delivered_idle() {
        let freshness = super::super::stall_liveness::STALL_WATCHDOG_POSITIVE_LIVENESS_SECS;
        let now = fixture_updated_at_unix() + freshness as i64 + 10;
        let mut session = session_fixture(Some(FIXTURE_UPDATED_AT), true);
        let inflight = session.inflight.as_mut().expect("inflight fixture");
        inflight.terminal_delivery_committed = true;
        inflight.watcher_owns_live_relay = false;

        // Today the production snapshot can still carry Foreground for a
        // lingering committed row. The W0 adapter must honor the terminal
        // fence instead of treating that stale shape as a live relay.
        let mut relay = relay_fixture();
        relay.active_turn = RelayActiveTurn::Foreground;
        relay.mailbox_has_cancel_token = false;
        relay.mailbox_active_user_msg_id = None;
        relay.pending_discord_callback_msg_id = None;
        relay.watcher_owns_live_relay = false;
        relay.desynced = false;
        relay.last_relay_ts_ms = None;

        let assessment = classify_health_snapshot_at_lossy(
            Some(&ProviderKind::Codex),
            ChannelId::new(42),
            &session,
            &relay,
            now,
            now - super::super::recovery::STALL_WATCHDOG_THRESHOLD_SECS as i64 - 1,
        )
        .expect("terminal-committed row remains observable");

        assert_eq!(assessment.verdict, StallVerdict::DeliveredIdle);
        assert_eq!(
            assessment.reasons,
            vec![
                StallVerdictReason::DeliveryCommitted,
                StallVerdictReason::Idle,
            ]
        );
    }

    #[test]
    fn raw_health_separates_fresh_production_from_delivery_only() {
        let freshness = super::super::stall_liveness::STALL_WATCHDOG_POSITIVE_LIVENESS_SECS;
        let timestamp = fixture_updated_at_unix();
        let fresh_now = timestamp + 1;
        let session = session_fixture(Some(FIXTURE_UPDATED_AT), true);
        let mut relay = relay_fixture();
        relay.desynced = false;
        let fresh_inflight = classify_health_snapshot_at_lossy(
            Some(&ProviderKind::Codex),
            ChannelId::new(42),
            &session,
            &relay,
            fresh_now,
            fresh_now - super::super::recovery::STALL_WATCHDOG_THRESHOLD_SECS as i64 - 1,
        )
        .expect("fresh inflight fixture");
        assert_eq!(fresh_inflight.verdict, StallVerdict::ProducerLive);
        assert_eq!(
            fresh_inflight.reasons,
            vec![StallVerdictReason::ProducerActivityRecent]
        );

        let stale_now = timestamp + freshness as i64 + 10;
        let mut relay = relay_fixture();
        relay.desynced = false;
        relay.last_relay_ts_ms = Some(stale_now.saturating_mul(1000));
        let fresh_frontier = classify_health_snapshot_at_lossy(
            Some(&ProviderKind::Codex),
            ChannelId::new(42),
            &session,
            &relay,
            stale_now,
            stale_now - super::super::recovery::STALL_WATCHDOG_THRESHOLD_SECS as i64 - 1,
        )
        .expect("fresh relay frontier fixture");
        assert_eq!(fresh_frontier.verdict, StallVerdict::ControlPlaneDesync);
        assert_eq!(
            fresh_frontier.reasons,
            vec![
                StallVerdictReason::NoPositiveLiveness,
                StallVerdictReason::FrontierAdvancedRecently,
            ]
        );
    }

    #[test]
    fn raw_health_inflight_a_alive_watcher_b_dead_mismatch_is_control_plane_desync() {
        let timestamp = fixture_updated_at_unix();
        let mut session = session_fixture(Some(FIXTURE_UPDATED_AT), true);
        session.tmux_session = Some("inflight-a".to_string());
        session.tmux_session_mismatch = true;
        let mut relay = relay_fixture();
        relay.tmux_session = session.tmux_session.clone();
        // Model the pre-fix cross-session sample (dead watcher B). Even if a
        // stale adapter supplies it, the identity mismatch cannot become A's
        // affirmative death signal.
        relay.tmux_alive = Some(false);
        relay.desynced = session.desynced(true, true);

        let assessment = classify_health_snapshot_at_lossy(
            Some(&ProviderKind::Codex),
            ChannelId::new(42),
            &session,
            &relay,
            timestamp + 1,
            timestamp - super::super::recovery::STALL_WATCHDOG_THRESHOLD_SECS as i64 - 1,
        )
        .expect("mismatched watcher remains observable");

        assert_eq!(assessment.verdict, StallVerdict::ControlPlaneDesync);
        assert!(assessment.reasons.contains(&StallVerdictReason::Desynced));
    }

    #[test]
    fn health_detail_mailbox_serializes_unavailable_shadow_verdict_as_null() {
        let mailbox = MailboxHealthSnapshot {
            tail_observation: Default::default(),
            provider: ProviderKind::Codex.as_str().to_string(),
            channel_id: 42,
            has_cancel_token: false,
            queue_depth: 0,
            recovery_started: false,
            active_request_owner: None,
            active_user_message_id: None,
            agent_turn_status: "idle",
            watcher_attached: false,
            inflight_state_present: false,
            tmux_present: false,
            process_present: false,
            active_dispatch_present: false,
            stall_shadow_verdict: None,
            #[cfg(unix)]
            reachability: RelayVerdictReport::of(
                &compose_relay_verdict(
                    ReachabilityVerdict::unknown(
                        ReachabilityUnknownReason::TranscriptUnresolved,
                        30,
                    ),
                    ExternalRelayVerdict::Unknown,
                ),
                false,
            ),
            // #5071 relay-tail S1 (I-4): the E2 shape — no coordinate entry
            // while a durable row still names a relayed offset.
            frontier_provenance: FrontierProvenanceReport::of(
                FrontierProvenance::observe(
                    CoordFrontierObservation::Absent,
                    DurableFrontierObservation::observe(Some(4_096), Some(7), None, None),
                ),
                None,
            ),
            relay_stall_state: RelayStallState::Healthy,
            relay_health: relay_fixture(),
        };

        let serialized = serde_json::to_value(mailbox).expect("serialize health mailbox");
        assert_eq!(serialized["stall_shadow_verdict"], serde_json::Value::Null);
        // #5071 relay-tail S1 (I-4): the two witnesses reach the detail surface
        // as two fields, and the hypothesis they discriminate rides beside them.
        assert_eq!(
            serialized["frontier_provenance"]["coord_observation"]["kind"],
            "absent"
        );
        // r1 review (legA P1-1, legB P2-2): with no coordinate entry there is
        // no live generation for the row's to be compared against, so the
        // durable witness is `generation_unresolved` — H1's actual production
        // shape — and it is NOT reported as an agreement it never made.
        assert_eq!(
            serialized["frontier_provenance"]["durable_observation"]["kind"],
            "generation_unresolved"
        );
        assert_eq!(
            serialized["frontier_provenance"]["hypothesis"],
            "coord_entry_absent_with_durable_row"
        );
        assert!(
            serialized["frontier_provenance"]["counterpart_coord_observation"].is_null(),
            "a channel off any parent/thread axis reports no counterpart"
        );
        // #5071 T4-B6 (4987 §4.4): the composed verdict is published on the
        // same detail entry, and under `Structural` it announces that it
        // decided nothing.
        #[cfg(unix)]
        {
            assert_eq!(serialized["reachability"]["verdict"], "unknown");
            assert_eq!(
                serialized["reachability"]["reason"],
                "transcript_unresolved"
            );
            assert_eq!(
                serialized["reachability"]["governs_health_polarity"],
                serde_json::Value::Bool(false)
            );
        }
    }
}

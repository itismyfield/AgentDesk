use serde::Serialize;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayActiveTurn {
    None,
    Foreground,
    ExplicitBackground,
}

impl RelayActiveTurn {
    fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }
}

enum_labels!(
    #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum RelayStallState {
        Healthy => "healthy",
        ActiveForegroundStream => "active_foreground_stream",
        ExplicitBackgroundWork => "explicit_background_work",
        TmuxAliveRelayDead => "tmux_alive_relay_dead",
        StaleThreadProof => "stale_thread_proof",
        OrphanPendingToken => "orphan_pending_token",
        QueueBlocked => "queue_blocked",
        QueueParked => "queue_parked",
    }
    pub fn as_str(self) -> &'static str
);

impl RelayStallState {
    pub fn should_log_at_debug(self) -> bool {
        !matches!(
            self,
            Self::Healthy | Self::ActiveForegroundStream | Self::ExplicitBackgroundWork
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CoordFrontierObservation {
    Advanced { offset: u64 },
    PresentZero,
    Absent,
}

impl CoordFrontierObservation {
    pub fn observe(confirmed_end_offset: Option<u64>) -> Self {
        match confirmed_end_offset {
            None => Self::Absent,
            Some(0) => Self::PresentZero,
            Some(offset) => Self::Advanced { offset },
        }
    }
}

#[derive(Debug, Serialize)]
pub struct FrontierProvenanceReport {
    pub coord_observation: CoordFrontierObservation,
    pub counterpart_coord_observation: Option<CoordFrontierObservation>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RelayHealthSnapshot {
    pub provider: String,
    pub channel_id: u64,
    pub active_turn: RelayActiveTurn,
    pub tmux_session: Option<String>,
    pub tmux_alive: Option<bool>,
    pub watcher_attached: bool,
    pub watcher_attached_stale: bool,
    pub watcher_owner_channel_id: Option<u64>,
    pub watcher_owns_live_relay: bool,
    pub delivery_active: bool,
    pub mailbox_has_cancel_token: bool,
    pub mailbox_active_user_msg_id: Option<u64>,
    pub mailbox_turn_started_at_ms: Option<i64>,
    pub mailbox_turn_age_secs: Option<u64>,
    pub queue_depth: usize,
    pub queue_parked: bool,
    pub pending_discord_callback_msg_id: Option<u64>,
    pub pending_thread_proof: bool,
    pub parent_channel_id: Option<u64>,
    pub thread_channel_id: Option<u64>,
    pub last_relay_ts_ms: Option<i64>,
    pub last_relay_age_secs: Option<u64>,
    pub last_outbound_activity_ms: Option<i64>,
    pub last_capture_offset: Option<u64>,
    pub last_relay_offset: u64,
    pub unread_bytes: Option<u64>,
    pub desynced: bool,
    pub stale_thread_proof: bool,
}

impl RelayHealthSnapshot {
    #[cfg(any(test, feature = "test-support"))]
    pub fn test_snapshot() -> Self {
        Self {
            provider: "codex".to_string(),
            channel_id: 42,
            active_turn: RelayActiveTurn::None,
            tmux_session: None,
            tmux_alive: None,
            watcher_attached: false,
            watcher_attached_stale: false,
            watcher_owner_channel_id: None,
            watcher_owns_live_relay: false,
            delivery_active: false,

            mailbox_has_cancel_token: false,
            mailbox_active_user_msg_id: None,
            mailbox_turn_started_at_ms: None,
            mailbox_turn_age_secs: None,
            queue_depth: 0,
            queue_parked: false,
            pending_discord_callback_msg_id: None,
            pending_thread_proof: false,
            parent_channel_id: None,
            thread_channel_id: None,
            last_relay_ts_ms: None,
            last_relay_age_secs: None,
            last_outbound_activity_ms: None,
            last_capture_offset: None,
            last_relay_offset: 0,
            unread_bytes: None,
            desynced: false,
            stale_thread_proof: false,
        }
    }

    fn waiting_queue_state(&self) -> RelayStallState {
        if self.queue_parked {
            RelayStallState::QueueParked
        } else {
            RelayStallState::QueueBlocked
        }
    }

    fn has_live_relay_evidence(&self) -> bool {
        self.active_turn.is_active()
            || self.tmux_alive == Some(true)
            || self.watcher_attached
            || self.delivery_active
    }

    pub fn watcher_binding_is_not_a_live_relay_owner(&self) -> bool {
        !self.watcher_attached || self.watcher_attached_stale || !self.watcher_owns_live_relay
    }

    pub fn relay_frontier_never_advanced_with_unread_tail(&self) -> bool {
        self.desynced
            && self.tmux_alive == Some(true)
            && self.last_relay_ts_ms.is_none()
            && self.last_relay_offset == 0
            && self
                .last_capture_offset
                .is_some_and(|capture| capture > self.last_relay_offset)
            && (self.unread_bytes.is_some_and(|bytes| bytes > 0)
                || (self.unread_bytes.is_none()
                    && self.watcher_binding_is_not_a_live_relay_owner()))
    }
}

pub fn observation_age_secs(observed_at_ms: i64, event_at_ms: Option<i64>) -> Option<u64> {
    let elapsed_ms = observed_at_ms.checked_sub(event_at_ms?)?;
    (elapsed_ms >= 0).then_some(elapsed_ms as u64 / 1_000)
}

pub struct RelayStallClassifier;

impl RelayStallClassifier {
    pub fn classify(snapshot: &RelayHealthSnapshot) -> RelayStallState {
        if snapshot.tmux_alive == Some(true)
            && snapshot.desynced
            && (snapshot.watcher_binding_is_not_a_live_relay_owner()
                || snapshot.relay_frontier_never_advanced_with_unread_tail())
        {
            return RelayStallState::TmuxAliveRelayDead;
        }

        if snapshot.stale_thread_proof {
            return RelayStallState::StaleThreadProof;
        }

        if snapshot.mailbox_has_cancel_token
            && !snapshot.delivery_active
            && snapshot.tmux_alive != Some(true)
        {
            return RelayStallState::OrphanPendingToken;
        }

        if snapshot.queue_depth > 0 && !snapshot.has_live_relay_evidence() {
            return snapshot.waiting_queue_state();
        }

        match snapshot.active_turn {
            RelayActiveTurn::ExplicitBackground => RelayStallState::ExplicitBackgroundWork,
            RelayActiveTurn::Foreground => RelayStallState::ActiveForegroundStream,
            RelayActiveTurn::None if snapshot.queue_depth > 0 => snapshot.waiting_queue_state(),
            RelayActiveTurn::None => RelayStallState::Healthy,
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    fn dead_frontier_shape(
        unread_bytes: Option<u64>,
        watcher_attached: bool,
        watcher_attached_stale: bool,
        watcher_owns_live_relay: bool,
    ) -> RelayHealthSnapshot {
        RelayHealthSnapshot {
            desynced: true,
            tmux_alive: Some(true),
            last_relay_ts_ms: None,
            last_relay_offset: 0,
            last_capture_offset: Some(128),
            unread_bytes,
            watcher_attached,
            watcher_attached_stale,
            watcher_owns_live_relay,
            ..RelayHealthSnapshot::test_snapshot()
        }
    }

    #[test]
    fn dead_frontier_fires_on_an_unmeasured_tail_only_with_an_independent_witness() {
        let cases: Vec<(&str, Option<u64>, bool, bool, bool, bool)> = vec![
            (
                "measured waiting tail under a live owning watcher: the pre-S3 path, unchanged",
                Some(128),
                true,
                false,
                true,
                true,
            ),
            (
                "unmeasured tail with no other dead witness stays silent",
                None,
                true,
                false,
                true,
                false,
            ),
            (
                "unmeasured tail plus a stale watcher heartbeat fires",
                None,
                true,
                true,
                true,
                true,
            ),
            (
                "unmeasured tail plus a row that does not own the live relay fires",
                None,
                true,
                false,
                false,
                true,
            ),
            (
                "unmeasured tail plus no attached handle fires",
                None,
                false,
                false,
                true,
                true,
            ),
            (
                "a measured drained tail is a real measurement and the witness does not overrule it",
                Some(0),
                true,
                true,
                true,
                false,
            ),
            (
                "a measured waiting tail fires on the tail alone, witness or not",
                Some(128),
                true,
                true,
                true,
                true,
            ),
        ];
        for (label, unread_bytes, attached, stale, owns_live_relay, expected) in cases {
            let snapshot = dead_frontier_shape(unread_bytes, attached, stale, owns_live_relay);
            assert_eq!(
                snapshot.relay_frontier_never_advanced_with_unread_tail(),
                expected,
                "{label}"
            );
        }
    }

    #[test]
    fn dead_frontier_shared_conjuncts_still_gate_the_witness_disjunct() {
        let witnessed = || dead_frontier_shape(None, true, true, true);
        assert!(
            witnessed().relay_frontier_never_advanced_with_unread_tail(),
            "the witness row this test negates must itself fire"
        );

        let cases: Vec<(&str, RelayHealthSnapshot)> = vec![
            (
                "no desync",
                RelayHealthSnapshot {
                    desynced: false,
                    ..witnessed()
                },
            ),
            (
                "tmux is not alive, so this is not a live-pane dead relay",
                RelayHealthSnapshot {
                    tmux_alive: Some(false),
                    ..witnessed()
                },
            ),
            (
                "tmux liveness unknown",
                RelayHealthSnapshot {
                    tmux_alive: None,
                    ..witnessed()
                },
            ),
            (
                "the relay did emit once, so the frontier is not never-advanced",
                RelayHealthSnapshot {
                    last_relay_ts_ms: Some(1_777_001_234_000),
                    ..witnessed()
                },
            ),
            (
                "the relay frontier already moved off zero",
                RelayHealthSnapshot {
                    last_relay_offset: 128,
                    ..witnessed()
                },
            ),
            (
                "no capture coordinate to be ahead of the frontier",
                RelayHealthSnapshot {
                    last_capture_offset: None,
                    ..witnessed()
                },
            ),
            (
                "the capture coordinate never passed the frontier",
                RelayHealthSnapshot {
                    last_capture_offset: Some(0),
                    ..witnessed()
                },
            ),
        ];
        for (label, snapshot) in cases {
            assert!(
                !snapshot.relay_frontier_never_advanced_with_unread_tail(),
                "{label}"
            );
        }
    }

    #[test]
    fn s3_widening_moves_no_relay_stall_classification() {
        for attached in [false, true] {
            for stale in [false, true] {
                for owns_live_relay in [false, true] {
                    for unread_bytes in [None, Some(0_u64), Some(128_u64)] {
                        let snapshot =
                            dead_frontier_shape(unread_bytes, attached, stale, owns_live_relay);
                        let label = format!(
                            "attached={attached} stale={stale} owns_live_relay={owns_live_relay} unread_bytes={unread_bytes:?}"
                        );

                        let pre_s3_relay_dead = snapshot
                            .watcher_binding_is_not_a_live_relay_owner()
                            || snapshot.unread_bytes.is_some_and(|bytes| bytes > 0);
                        let s3_relay_dead = snapshot.watcher_binding_is_not_a_live_relay_owner()
                            || snapshot.relay_frontier_never_advanced_with_unread_tail();
                        assert_eq!(
                            s3_relay_dead, pre_s3_relay_dead,
                            "S3 moved the relay-dead branch for {label}"
                        );

                        let expected = if pre_s3_relay_dead {
                            RelayStallState::TmuxAliveRelayDead
                        } else {
                            RelayStallState::Healthy
                        };
                        assert_eq!(
                            RelayStallClassifier::classify(&snapshot),
                            expected,
                            "{label}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn relay_stall_classifier_is_table_driven() {
        let cases: Vec<(&str, RelayHealthSnapshot, RelayStallState)> = vec![
            (
                "idle with no relay evidence is healthy",
                RelayHealthSnapshot::test_snapshot(),
                RelayStallState::Healthy,
            ),
            (
                "foreground stream remains distinct from background work",
                RelayHealthSnapshot {
                    active_turn: RelayActiveTurn::Foreground,
                    delivery_active: true,
                    mailbox_has_cancel_token: true,
                    pending_discord_callback_msg_id: Some(9002),
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::ActiveForegroundStream,
            ),
            (
                "explicit background work is not folded into foreground",
                RelayHealthSnapshot {
                    active_turn: RelayActiveTurn::ExplicitBackground,
                    delivery_active: true,
                    mailbox_has_cancel_token: true,
                    pending_discord_callback_msg_id: Some(9002),
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::ExplicitBackgroundWork,
            ),
            (
                "live owned watcher with a dead relay frontier is classified relay-dead",
                RelayHealthSnapshot {
                    active_turn: RelayActiveTurn::Foreground,
                    delivery_active: true,
                    mailbox_has_cancel_token: true,
                    tmux_alive: Some(true),
                    watcher_attached: true,
                    watcher_owns_live_relay: true,
                    last_capture_offset: Some(128),
                    last_relay_offset: 0,
                    unread_bytes: Some(128),
                    desynced: true,
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::TmuxAliveRelayDead,
            ),
            (
                "live owned watcher with relay progress remains an active stream",
                RelayHealthSnapshot {
                    active_turn: RelayActiveTurn::Foreground,
                    delivery_active: true,
                    mailbox_has_cancel_token: true,
                    tmux_alive: Some(true),
                    watcher_attached: true,
                    watcher_owns_live_relay: true,
                    last_relay_ts_ms: Some(1_777_001_234_000),
                    last_capture_offset: Some(256),
                    last_relay_offset: 128,
                    unread_bytes: Some(128),
                    desynced: true,
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::ActiveForegroundStream,
            ),
            (
                "live tmux plus ownerless desync is relay-dead even during a foreground turn",
                RelayHealthSnapshot {
                    active_turn: RelayActiveTurn::Foreground,
                    delivery_active: true,
                    mailbox_has_cancel_token: true,
                    tmux_alive: Some(true),
                    desynced: true,
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::TmuxAliveRelayDead,
            ),
            (
                "stale thread proof takes precedence over a queued backlog",
                RelayHealthSnapshot {
                    queue_depth: 3,
                    pending_thread_proof: true,
                    stale_thread_proof: true,
                    thread_channel_id: Some(1001),
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::StaleThreadProof,
            ),
            (
                "mailbox cancel token without bridge or watcher evidence is orphaned",
                RelayHealthSnapshot {
                    mailbox_has_cancel_token: true,
                    mailbox_active_user_msg_id: Some(9001),
                    mailbox_turn_started_at_ms: None,
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::OrphanPendingToken,
            ),
            (
                "an attached execution is no delivery for a pending token",
                RelayHealthSnapshot {
                    active_turn: RelayActiveTurn::Foreground,
                    mailbox_has_cancel_token: true,
                    watcher_attached: true,
                    watcher_owns_live_relay: true,
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::OrphanPendingToken,
            ),
            (
                "queued work with no live relay evidence is blocked",
                RelayHealthSnapshot {
                    queue_depth: 2,
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::QueueBlocked,
            ),
            (
                "inputs past their retry cap are parked, not blocked",
                RelayHealthSnapshot {
                    queue_depth: 2,
                    queue_parked: true,
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::QueueParked,
            ),
            (
                "parked inputs beside a live idle pane are parked, not blocked",
                RelayHealthSnapshot {
                    queue_depth: 1,
                    queue_parked: true,
                    tmux_alive: Some(true),
                    ..RelayHealthSnapshot::test_snapshot()
                },
                RelayStallState::QueueParked,
            ),
        ];

        for (name, snapshot, expected) in cases {
            assert_eq!(
                RelayStallClassifier::classify(&snapshot),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn observation_age_rejects_future_and_overflowing_timestamps() {
        assert_eq!(observation_age_secs(10_000, Some(9_001)), Some(0));
        assert_eq!(observation_age_secs(10_000, Some(11_000)), None);
        assert_eq!(observation_age_secs(i64::MAX, Some(i64::MIN)), None);
        assert_eq!(observation_age_secs(10_000, None), None);
    }

    #[test]
    fn serialized_snapshot_exposes_ages_but_not_internal_recheck_proof() {
        let value = serde_json::to_value(RelayHealthSnapshot::test_snapshot()).unwrap();

        assert!(value.get("mailbox_turn_age_secs").is_some());
        assert!(value.get("last_relay_age_secs").is_some());
        assert!(value.get("unpaired_active_token_reconfirmed").is_none());
    }

    fn contending_identity_resolved_shape() -> RelayHealthSnapshot {
        RelayHealthSnapshot {
            active_turn: RelayActiveTurn::Foreground,
            delivery_active: true,
            mailbox_has_cancel_token: true,
            tmux_alive: Some(true),
            desynced: true,
            watcher_attached: true,
            watcher_attached_stale: false,
            watcher_owns_live_relay: true,
            last_relay_ts_ms: Some(1_788_000_000_000),
            last_relay_offset: 128,
            last_capture_offset: Some(256),
            unread_bytes: Some(128),
            ..RelayHealthSnapshot::test_snapshot()
        }
    }

    #[test]
    fn contending_turn_identities_do_not_classify_tmux_alive_relay_dead() {
        assert_eq!(
            RelayStallClassifier::classify(&contending_identity_resolved_shape()),
            RelayStallState::ActiveForegroundStream,
            "a resolved contention over a live OWNED relay stays the foreground \
             stream it is, and is not a dead relay"
        );

        assert_eq!(
            RelayStallClassifier::classify(&RelayHealthSnapshot {
                watcher_owns_live_relay: false,
                ..contending_identity_resolved_shape()
            }),
            RelayStallState::TmuxAliveRelayDead,
            "an UNresolved contention leaves no live owner and must still be caught"
        );
    }
}

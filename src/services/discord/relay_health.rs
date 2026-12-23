//! Derived relay-health model and side-effect-free stall classification.
//!
//! The runtime remains the source of truth. The classifiers describe a
//! point-in-time, read-only view that health endpoints and future recovery
//! paths can share.

use serde::Serialize;
mod frontier;
pub use frontier::{RelayFrontierMutationGuard, RelayFrontierToken};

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

// ---------------------------------------------------------------------------
// #5071 relay-tail S1 (I-4): frontier provenance
// ---------------------------------------------------------------------------

/// What the in-memory relay-coordinate map said about this channel's frontier.
///
/// `Absent` is NOT `Advanced { offset: 0 }`. The map holding no entry and an
/// entry holding a zero are different observations, and
/// `health::session_enrichment::load` flattens both into the same `0` through
/// its `unwrap_or((0, 0, 0))` — which is why E2's frontier reads cannot be
/// attributed to either. This records which of the two happened.
///
/// Recording only: every value derived from the coordinate keeps its current
/// source and polarity. Making an unsourced frontier *unknown* is S2's change,
/// not this one's.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CoordFrontierObservation {
    /// The map holds an entry whose `confirmed_end_offset` is past zero.
    Advanced { offset: u64 },
    /// The map holds an entry that has never committed a byte.
    PresentZero,
    /// The map holds no entry for this channel at all.
    Absent,
}

impl CoordFrontierObservation {
    /// `None` means the lookup missed; `Some` carries that entry's
    /// `confirmed_end_offset`.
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
    /// #3277 (Defect D): the attached watcher handle's heartbeat is stale.
    /// Cancel flags are handled by watcher replacement paths and are not folded
    /// into this heartbeat label. `false` whenever `watcher_attached` is false.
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

    /// The three watcher terms that each say this binding is NOT a live relay
    /// owner: no handle attached, an attached handle whose heartbeat is stale
    /// (`watcher_attached_stale`), or an in-flight row that does not record the
    /// watcher as owning the live relay. `watcher_owns_live_relay` is read off
    /// the row (`SessionEnrichment::watcher_owns_live_relay`) and not off the
    /// handle, so the first and third terms are independent observations rather
    /// than one restated twice.
    pub fn watcher_binding_is_not_a_live_relay_owner(&self) -> bool {
        !self.watcher_attached || self.watcher_attached_stale || !self.watcher_owns_live_relay
    }

    /// True for the restart/desync signature where a watcher handle still looks
    /// live and may even own the tmux session, but the relay frontier never
    /// advanced while the transcript/capture accumulated bytes.
    ///
    /// #5071 relay-tail S3: the tail term is a disjunction because on its own it
    /// now UNDER-fires. `unread_bytes` became three-valued when S1 withdrew the
    /// durable-frontier synthesis, and its `None` — the enumeration is on
    /// [`Self::idle_witness_tail_is_not_waiting`] — makes `is_some_and(> 0)`
    /// false without anything having been measured, silencing dead frontiers
    /// that are otherwise fully witnessed. Of that three-arm enumeration, the
    /// only arm this disjunct can actually reach in production is the third
    /// (row/binding tmux mismatch → frontier unattributable): the other two
    /// arms leave `last_capture_offset` at `None` as well, so they already fall
    /// out of the `capture > relay` conjunct above and stay permanently silent
    /// after S3. In that reachable arm `desynced` is implied (the mismatch is
    /// one of its disjuncts in `session_enrichment`), so the effective gate is
    /// mismatch + live pane + capture ahead of a never-moved frontier + an
    /// independent witness. The second disjunct fires those from
    /// evidence that never passes through the tail:
    /// [`Self::watcher_binding_is_not_a_live_relay_owner`]. It is gated on the
    /// tail being unmeasured, so a measured `Some(0)` keeps its S2 meaning — a
    /// real drained-tail measurement, which this predicate does not overrule —
    /// and an unmeasured tail still never fires this predicate by itself.
    ///
    /// `last_capture_offset > 0` is deliberately NOT restated in that disjunct:
    /// the `capture > self.last_relay_offset` conjunct above already entails it
    /// for every `u64` value of `last_relay_offset`, and the `last_relay_offset
    /// == 0` conjunct entails it a second time.
    ///
    /// A dead tmux session is not available as one of those witnesses:
    /// `tmux_alive == Some(true)` is a conjunct here, so every shape this
    /// predicate describes is a live pane whose relay is dead.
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

    /// #5071 relay-tail S2: the reading of `unread_bytes` that 4987 §-1.4's
    /// second alive witness needs — see the `pane_idle_confirmed` call site in
    /// `health::snapshot`.
    /// The first arm is the channel with NO row, where none of those three can
    /// even be asked: no row, no `output_path`, no capture coordinate, so the
    /// field is `None` structurally and never carried a measurement. Requiring
    /// `Some(0)` there would deny the witness to every rowless channel rather
    /// than reject evidence, so the arm keeps them.
    ///
    /// The second arm is NOT "an active turn" and does not claim a row implies a
    /// readable path. A row present with `active_turn == None` is a live shape —
    /// `health::snapshot::relay_active_turn_from_inflight` reports `None` for a
    /// #3631 rebind-origin row and for an ownerless TUI-direct `ExternalInput`
    /// row — and such a row may itself have no `output_path` at all. All this
    /// arm requires is that the measurement was attempted and read empty: with a
    /// row present the `None` is unknown, and an unknown tail cannot witness
    /// liveness whether the stat failed, the path was absent or the frontier was
    /// unattributable. That is the fail-closed reading.
    pub fn idle_witness_tail_is_not_waiting(&self) -> bool {
        if !self.delivery_active {
            return true;
        }
        self.unread_bytes == Some(0)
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

    /// #5071 relay-tail S2: the full three-valued table for the alive witness's
    /// tail term, on both sides of the row-present split.
    ///
    /// The two rows that matter: `None` with no row keeps the witness (that is
    /// the rowless idle population), and `None` WITH a row — an unknown tail,
    /// not a drained one — no longer helps assert liveness.
    #[test]
    fn idle_witness_tail_reads_unmeasured_as_waiting_only_when_a_row_is_present() {
        let cases: Vec<(&str, bool, Option<u64>, bool)> = vec![
            (
                "no row, unmeasured: nothing could be waiting",
                false,
                None,
                true,
            ),
            ("row present, measured drained", true, Some(0), true),
            (
                "row present, unmeasured tail withholds the witness",
                true,
                None,
                false,
            ),
            ("row present, measured tail waiting", true, Some(128), false),
            // No row is the only producer of `None` for a rowless channel, so
            // the two rows below are unreachable through
            // `SessionEnrichment::load`; they pin the predicate's polarity
            // rather than a live shape.
            ("no row, measured drained", false, Some(0), true),
            ("no row, measured tail waiting", false, Some(128), true),
        ];
        for (label, delivery_active, unread_bytes, expected) in cases {
            let snapshot = RelayHealthSnapshot {
                delivery_active,
                unread_bytes,
                ..RelayHealthSnapshot::test_snapshot()
            };
            assert_eq!(
                snapshot.idle_witness_tail_is_not_waiting(),
                expected,
                "{label}"
            );
        }
    }

    /// The shape every #5071 relay-tail S3 row shares: a live pane, a desync,
    /// and a capture coordinate ahead of a relay frontier that never moved. Only
    /// the tail term and the three watcher terms vary across the rows.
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

    /// #5071 relay-tail S3: the tail term alone under-fires once S1 made
    /// `unread_bytes` three-valued, so an independent watcher witness fires the
    /// predicate on an unmeasured tail — and only on an unmeasured one.
    ///
    /// Deleting the `watcher_binding_is_not_a_live_relay_owner()` disjunct from
    /// the predicate kills the three witness rows; deleting the
    /// `unread_bytes.is_none()` gate beside it kills the drained-tail row.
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

    /// S3 widened the tail term and nothing else: the shared conjuncts still
    /// gate every firing, the witness-driven one included.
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

    /// #5071 relay-tail S3 blast radius at the one consumer that CLASSIFIES
    /// rather than repairs. `classify` guards its predicate read with
    /// `watcher_binding_is_not_a_live_relay_owner()`, which is exactly what the
    /// new disjunct requires, so `A || (rest && (U || (!measured && A)))`
    /// absorbs back to the pre-S3 `A || (rest && U)`. This enumerates the whole
    /// watcher x tail cross-product on the dead-frontier shape and finds no
    /// input whose classification moved.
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

                        // Every shared conjunct of the predicate holds on this
                        // shape, so its pre-S3 value here was exactly the tail
                        // term — which is what makes this a faithful stand-in
                        // for the branch `classify` took before S3.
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

    /// #5833 DoD 4 — the classifier's side of the contending-identity fixture.
    ///
    /// The moment AFTER two contending identities resolve to one owner still
    /// carries the transient `desynced` the race left behind, on a live pane.
    /// That pair alone must not read as a dead relay: the surviving identity IS
    /// the recorded live relay owner and its frontier HAS moved, so
    /// `TmuxAliveRelayDead` — which would recover a channel whose relay is in
    /// fact live and owned — must not be returned. `ActiveForegroundStream` is
    /// asserted rather than a bare `!= TmuxAliveRelayDead`, which it subsumes.
    ///
    /// Both conjuncts that could fire it are false for a STRUCTURAL reason here,
    /// not a tail reason: an owner is recorded, and `last_relay_ts_ms` is `Some`
    /// with `last_relay_offset` off zero. `unread_bytes` therefore cannot move
    /// this verdict at all — `relay_frontier_never_advanced_with_unread_tail`
    /// short-circuits on `last_relay_ts_ms.is_none()` — so one measured row is
    /// asserted, not a loop of readings that cannot differ. The three-valued
    /// `None` reading stays the subject of the S3 tests above.
    #[test]
    fn contending_turn_identities_do_not_classify_tmux_alive_relay_dead() {
        assert_eq!(
            RelayStallClassifier::classify(&contending_identity_resolved_shape()),
            RelayStallState::ActiveForegroundStream,
            "a resolved contention over a live OWNED relay stays the foreground \
             stream it is, and is not a dead relay"
        );

        // Non-vacuity: this shape is ONE field away from the state it denies.
        // Withdraw the resolution and the same live pane plus desync DOES
        // classify relay-dead, so the assertion above rests on the contention
        // having resolved, not on the shape being unable to reach that state.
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

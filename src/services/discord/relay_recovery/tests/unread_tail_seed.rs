use crate::services::discord::health::unread_tail_seed::*;

/// The seed's current snapshot with the mailbox turn cleared, so the row alone names the episode.
async fn rowed_snapshot(
    seed: &UnreadTailSeed,
) -> crate::services::discord::health::WatcherStateSnapshot {
    let registry = &seed.registry;
    let channel = seed.channel.get();
    let mut snapshot = registry
        .snapshot_watcher_state_for_provider(&seed.provider, channel)
        .await
        .expect("fixture snapshot");
    (
        snapshot.mailbox_active_user_msg_id,
        snapshot.mailbox_active_turn_nonce,
    ) = (None, None);
    snapshot
}

/// Refusals nothing names are never folded together, and a measured backlog is never one.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unmeasured_tail_refusals_nothing_names_are_never_folded() {
    use super::UNREAD_TAIL_SITE_STALE_MAILBOX;
    let Some(seed) = UnreadTailSeed::start(5_996_140_001, UnreadTailShape::RowOutputMissing).await
    else {
        return;
    };
    let (provider, channel) = (&seed.provider, seed.channel.get());
    let count = || seed.refusals().len();

    let mut rowless = rowed_snapshot(&seed).await;
    rowless.inflight_identity = None;
    for session in ["AgentDesk-claude-5996-a", "AgentDesk-claude-5996-b"] {
        rowless.tmux_session = Some(session.to_string());
        let other = UNREAD_TAIL_SITE_STALE_MAILBOX;
        super::record_unmeasured_tail_refusal_for_snapshot(provider, channel, &rowless, other);
    }
    assert_eq!(count(), 2, "a row-less session change is a new refusal");

    let mut measured = rowed_snapshot(&seed).await;
    (measured.unread_bytes, measured.relay_health.unread_bytes) = (Some(64), Some(64));
    measured.mailbox_active_user_msg_id = Some(64); // an ungraded episode
    assert!(!super::stale_mailbox_idle_tail_admits(
        provider, &measured, true
    ));
    assert_eq!(count(), 2, "a measured backlog is no wedge");
}

/// A retained snapshot never keys the row that replaced its turn: two births, two records.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_snapshot_never_keys_a_later_birth() {
    let Some(seed) = UnreadTailSeed::start(5_996_140_002, UnreadTailShape::RowOutputMissing).await
    else {
        return;
    };
    let (provider, channel) = (&seed.provider, seed.channel.get());
    let record = |snapshot: &crate::services::discord::health::WatcherStateSnapshot| {
        let site = super::UNREAD_TAIL_SITE_STALE_MAILBOX;
        super::record_unmeasured_tail_refusal_for_snapshot(provider, channel, snapshot, site)
    };
    let retained = rowed_snapshot(&seed).await;
    edit_persisted_row(provider, channel, |row| row["turn_nonce"] = "B".into());
    record(&retained);
    record(&rowed_snapshot(&seed).await);
    assert_eq!(seed.refusals().len(), 2, "{:?}", seed.refusals());
}

/// The seed's current manual decision, with its mailbox turn cleared as in [`rowed_snapshot`].
async fn rowed_decision(seed: &UnreadTailSeed) -> super::RelayRecoveryDecision {
    let snapshot = rowed_snapshot(seed).await;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let (health, stall) = (&snapshot.relay_health, snapshot.relay_stall_state);
    let mut decision = super::plan_relay_recovery(health, stall, now_ms);
    decision.affected.mailbox_active_user_msg_id = None;
    decision
}

/// A retained manual decision never keys the row that replaced its turn: two births, two records.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retained_decision_never_keys_a_later_birth() {
    let shape = UnreadTailShape::ForeignWatcher { answer: false };
    let Some(seed) = UnreadTailSeed::start(5_996_140_004, shape).await else {
        return;
    };
    let provider = &seed.provider;
    let admits = |decision: &super::RelayRecoveryDecision| {
        super::reattach_idle_clear_tail_admits(provider, decision, &seed.tmux_session)
    };
    let retained = rowed_decision(&seed).await;
    assert_eq!(retained.evidence.unread_bytes, None, "{retained:?}");
    edit_persisted_row(provider, seed.channel.get(), |row| {
        row["turn_nonce"] = "B".into()
    });
    assert!(!admits(&retained));
    assert!(!admits(&rowed_decision(&seed).await));
    assert_eq!(seed.refusals().len(), 2, "{:?}", seed.refusals());
}

/// Mailbox turns A, B, A on one site: every call refuses, but A's grading outlives B's.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_returning_mailbox_turn_keeps_its_prior_grading() {
    let Some(seed) = UnreadTailSeed::start(5_996_140_006, UnreadTailShape::RowOutputMissing).await
    else {
        return;
    };
    let mut snapshot = rowed_snapshot(&seed).await;
    for (turn, expected) in [("A", 1), ("B", 2), ("A", 2)] {
        snapshot.mailbox_active_turn_nonce = Some(turn.to_string());
        assert!(!super::stale_mailbox_idle_tail_admits(
            &seed.provider,
            &snapshot,
            true
        ));
        assert_eq!(seed.refusals().len(), expected, "after turn {turn}");
    }
}

impl UnreadTailSeed {
    pub(crate) fn refusals(&self) -> Vec<serde_json::Value> {
        unmeasured_tail_refusals(self.channel.get())
    }
}

pub(crate) fn unmeasured_tail_refusals(channel: u64) -> Vec<serde_json::Value> {
    crate::services::observability::events::recent(500)
        .into_iter()
        .filter(|event| event.event_type == "invariant_violation")
        .filter(|event| event.channel_id == Some(channel))
        .filter(|event| {
            event.payload["invariant"]
                == crate::services::observability::LIVE_TURN_PROVEN_BY_PROGRESS_INVARIANT
        })
        .map(|event| event.payload["details"].clone())
        .filter(|details| details.get("site").is_some())
        .collect()
}

//! The stall clock at the actor API: which drain events wipe it and which leave it running.
use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

use super::super::actor_hydrate_regression_tests::make_intervention;
use super::super::{
    ActiveTurnKind, ChannelMailboxHandle, ChannelMailboxRegistry, QueuePersistenceContext,
};
use super::*;
use crate::services::provider::{CancelToken, ProviderKind};

/// One tick past the fail-open window; no test can reach it by waiting.
const PAST_THE_WINDOW: Duration = Duration::from_secs(INBOUND_ORDER_FAIL_OPEN_AFTER.as_secs() + 1);

struct Channel {
    _root: crate::config::TestRuntimeRootGuard,
    _registry: ChannelMailboxRegistry,
    handle: ChannelMailboxHandle,
    persistence: QueuePersistenceContext,
}

impl Channel {
    fn new(channel_id: u64) -> Self {
        let root = crate::config::TestRuntimeRootGuard::new();
        let registry = ChannelMailboxRegistry::default();
        Self {
            _root: root,
            handle: registry.handle(ChannelId::new(channel_id)),
            _registry: registry,
            persistence: QueuePersistenceContext::new(
                &ProviderKind::Claude,
                "restore-streak",
                None,
            ),
        }
    }

    async fn enqueue(&self, message_id: u64) {
        let queued = make_intervention(message_id, &format!("queued {message_id}"), Instant::now());
        let result = self.handle.enqueue(queued, self.persistence.clone()).await;
        assert!(
            result.enqueued,
            "the ordering assertions need {message_id} queued"
        );
    }

    /// A claim as Discord text intake makes it: behind queued work.
    async fn claim(&self, message_id: u64) -> bool {
        let token = Arc::new(CancelToken::new());
        self.claim_with(token, message_id, TurnAdmissionOrder::BehindQueue)
            .await
    }

    async fn claim_with(
        &self,
        token: Arc<CancelToken>,
        message_id: u64,
        order: TurnAdmissionOrder,
    ) -> bool {
        let (owner, message) = (UserId::new(5_985), MessageId::new(message_id));
        let claim = self.handle.try_start_turn_kinded_with_persistence(
            token,
            owner,
            message,
            ActiveTurnKind::UserOrAgent,
            order,
            self.persistence.clone(),
        );
        claim.await.started
    }

    /// One drain round the head does not survive: dequeue it, let `arrival` arm
    /// the clock and age it past the window, then hand the head back.
    async fn round_restoring_head(&self, head: u64, arrival: u64) {
        let taken = self.handle.take_next_soft(self.persistence.clone()).await;
        let promoted = taken.intervention.expect("the head must be promotable");
        assert_eq!(promoted.message_id.get(), head, "the expected head leads");
        let lease = taken.dispatch_lease.expect("promotion holds a lease");
        assert!(
            !self.claim(arrival).await,
            "the arrival waits behind the head"
        );
        self.handle
            .age_inbound_waits_for_test(PAST_THE_WINDOW)
            .await;
        let persistence = self.persistence.clone();
        let restored = self
            .handle
            .restore_dequeued_head(promoted, persistence, lease);
        assert!(restored.await.enqueued, "the head returns to the front");
    }
}

/// A head whose dispatch keeps failing comes back every round. Only the first returns, one per
/// backstop round the window spans, wipe it; past those the stalled window fails open.
#[tokio::test]
async fn a_head_that_keeps_returning_unclaimed_stops_wiping_the_stall_window() {
    let channel = Channel::new(5_985_101);
    let head = 5_985_201;
    channel.enqueue(head).await;

    for round in 0..3 {
        channel.round_restoring_head(head, 5_985_210 + round).await;
        let latecomer = 5_985_220 + round;
        assert!(
            !channel.claim(latecomer).await,
            "return {round} of the head ends a drain round, so the window restarts"
        );
    }
    channel.round_restoring_head(head, 5_985_213).await;

    assert!(
        channel.claim(5_985_223).await,
        "a fourth unclaimed return is a wedge, so the stalled window fails open"
    );
}

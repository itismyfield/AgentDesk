//! A completion may retire only its own actor, claim history and captured signals.

use super::super::{
    ChannelMailboxHandle, ChannelMailboxRegistry, ChannelMailboxSnapshot, ClaimObservation,
};
use super::MailboxPurgeOutcome;
use crate::services::provider::CancelToken;
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::Arc;

fn assert_registered(
    registry: &ChannelMailboxRegistry,
    channel: ChannelId,
    expected: &ChannelMailboxHandle,
) {
    assert!(
        registry
            .peek(channel)
            .is_some_and(|current| current.same_actor(expected))
    );
    assert!(
        ChannelMailboxRegistry::global_handle(channel)
            .is_some_and(|current| current.same_actor(expected))
    );
    assert!(
        registry
            .recovery_done
            .get(&channel)
            .is_some_and(|signal| Arc::ptr_eq(signal.value(), expected.recovery_done()))
    );
    assert!(
        ChannelMailboxRegistry::global_recovery_done(channel)
            .is_some_and(|signal| Arc::ptr_eq(&signal, expected.recovery_done()))
    );
}

fn purge_epoch(channel: ChannelId) -> u64 {
    let ClaimObservation::NoActor { purge_epoch, .. } =
        ChannelMailboxSnapshot::no_actor(channel).claim_observation
    else {
        unreachable!("no-actor snapshot carries its purge epoch");
    };
    purge_epoch
}

async fn start(handle: &ChannelMailboxHandle, message: u64) {
    assert!(
        handle
            .try_start_turn(
                Arc::new(CancelToken::new()),
                UserId::new(7),
                MessageId::new(message)
            )
            .await
    );
}

#[tokio::test]
async fn stale_actor_cannot_retire_replacement() {
    let registry = ChannelMailboxRegistry::default();
    let channel = ChannelId::new(93_293_203);
    let old = registry.handle(channel);
    let observed = old.snapshot().await.claim_observation;
    assert_eq!(
        registry.remove_idle_entry(channel).await,
        MailboxPurgeOutcome::Removed
    );
    let replacement = registry.handle(channel);
    let signal = registry.turn_finished(channel);
    let epoch = purge_epoch(channel);

    assert_eq!(
        registry
            .remove_idle_entry_if_current(channel, &old, observed)
            .await,
        MailboxPurgeOutcome::RefusedLiveWork("actor_changed")
    );

    assert_registered(&registry, channel, &replacement);
    assert!(Arc::ptr_eq(&registry.turn_finished(channel), &signal));
    assert_eq!(purge_epoch(channel), epoch);
    start(&replacement, 11).await;
    assert!(replacement.hard_stop().await.removed_token.is_some());
    assert_eq!(
        registry.remove_idle_entry(channel).await,
        MailboxPurgeOutcome::Removed
    );
}

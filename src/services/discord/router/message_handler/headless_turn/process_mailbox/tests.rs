use super::*;

use std::sync::atomic::AtomicU64;
use std::time::Duration;

use poise::serenity_prelude::{MessageId, UserId};
use serde_json::{Value, json};

use crate::services::discord::make_shared_data_for_tests_with_storage;
use crate::services::discord::turn_finalizer::test_support::with_isolated_runtime_root;
use crate::services::turn_orchestrator::{Intervention, QueuePersistenceContext, TokenFinish};

const OWNED: ProcessMailboxScope = ProcessMailboxScope::RoutineOwnedThread;
static NEXT_CHANNEL: AtomicU64 = AtomicU64::new(61_018_401);

fn process_metadata() -> Value {
    json!({"routine_id": "process-mailbox-test", "execution_mode": "process", "execution_strategy": "fresh"})
}

struct Fixture {
    shared: Arc<SharedData>,
    channel: ChannelId,
    token: Arc<CancelToken>,
    mailbox: ChannelMailboxHandle,
}

impl Fixture {
    async fn new(provider: ProviderKind) -> (Self, ProcessMailbox) {
        Self::with_user_message(provider, 123).await
    }

    async fn with_user_message(
        provider: ProviderKind,
        user_message_id: u64,
    ) -> (Self, ProcessMailbox) {
        Self::with_storage(provider, user_message_id, None).await
    }

    async fn with_storage(
        provider: ProviderKind,
        user_message_id: u64,
        pg_pool: Option<sqlx::PgPool>,
    ) -> (Self, ProcessMailbox) {
        let mut shared = make_shared_data_for_tests_with_storage(pg_pool);
        Arc::get_mut(&mut shared)
            .expect("unshared fixture")
            .provider = provider.clone();
        shared.settings.write().await.provider = provider;
        let channel = ChannelId::new(NEXT_CHANNEL.fetch_add(1, Ordering::Relaxed));
        let token = Arc::new(CancelToken::new());
        let mailbox = shared.mailbox(channel);
        assert!(
            mailbox
                .try_start_turn(
                    token.clone(),
                    UserId::new(7),
                    MessageId::new(user_message_id)
                )
                .await,
            "the fixture must claim a real mailbox episode"
        );
        let lease = capture((&shared, channel), &token, Some(&process_metadata()), OWNED)
            .await
            .expect("fresh process routine captures its active actor");
        (
            Self {
                shared,
                channel,
                token,
                mailbox,
            },
            lease,
        )
    }

    fn persistence(&self) -> QueuePersistenceContext {
        QueuePersistenceContext::new(&self.shared.provider, &self.shared.token_hash, None)
    }

    async fn settle(&self, cancelled_explicitly: bool) {
        if cancelled_explicitly {
            self.token.publish_cancel("routine_explicit_stop");
        } else {
            self.token.mark_completion_cleanup();
            self.token.cancelled.store(true, Ordering::Release);
        }
        self.finish(&self.token).await;
    }

    async fn finish(&self, token: &Arc<CancelToken>) {
        let result = self
            .mailbox
            .finish_turn_if_token(Some(token.clone()), self.persistence())
            .await;
        let TokenFinish::Finished(finished) = result else {
            panic!("the exact fixture episode must finish");
        };
        assert!(
            finished
                .removed_token
                .is_some_and(|removed| Arc::ptr_eq(&removed, token))
        );
    }

    fn assert_same_actor_retained(&self) {
        let retained = self
            .shared
            .mailbox_peek(self.channel)
            .expect("actor must be retained");
        assert!(
            retained.same_actor(&self.mailbox),
            "retention must preserve the captured actor"
        );
    }
}

async fn finalize(lease: ProcessMailbox) {
    let (tx, rx) = oneshot::channel();
    tx.send(BridgeCompletionSignal::Finalized).unwrap();
    lease.after_completion(rx, tokio::spawn(async {})).await;
}

#[tokio::test]
async fn predecessor_cannot_remove_a_live_or_already_finished_successor() {
    with_isolated_runtime_root(|| async {
        for successor_finished in [false, true] {
            let (fixture, lease) = Fixture::new(ProviderKind::Codex).await;
            fixture.settle(false).await;
            let successor = Arc::new(CancelToken::new());
            assert!(
                fixture
                    .mailbox
                    .try_start_turn(successor.clone(), UserId::new(7), MessageId::new(124),)
                    .await
            );
            if successor_finished {
                successor.mark_completion_cleanup();
                successor.cancelled.store(true, Ordering::Release);
                fixture.finish(&successor).await;
            }
            finalize(lease).await;
            fixture.assert_same_actor_retained();
            let current = fixture.mailbox.snapshot().await.cancel_token;
            if successor_finished {
                assert!(
                    current.is_none(),
                    "the claim fence protects an idle successor actor"
                );
            } else {
                assert!(current.is_some_and(|token| Arc::ptr_eq(&token, &successor)));
                assert!(!successor.cancelled.load(Ordering::Acquire));
            }
        }
    })
    .await;
}

#[path = "bridge_tests.rs"]
mod bridge_tests;

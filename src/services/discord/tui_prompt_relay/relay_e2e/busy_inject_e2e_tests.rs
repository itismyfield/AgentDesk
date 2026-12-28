use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId};

use super::RelayE2eHarness;
use super::discord_mock::{CHANNEL_ID, USER_ID};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::router::busy_inject_support as hook;
use crate::services::discord::runtime_store::dispatched;
use crate::services::provider::CancelToken;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::ActiveTurnKind;

fn fresh_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
    let ms = chrono::Utc::now().timestamp_millis() - 5_000 - DISCORD_EPOCH_MS;
    (u64::try_from(ms).expect("after the Discord epoch") << 22)
        | NEXT.fetch_add(1, Ordering::SeqCst)
}

struct Runtime {
    h: RelayE2eHarness,
    _db: TestPostgresDb,
}

async fn runtime() -> Runtime {
    let mut db = None;
    let h = RelayE2eHarness::start_bound_on(async {
        let fixture = TestPostgresDb::create().await;
        let pool = fixture.connect_and_migrate().await;
        db = Some(fixture);
        pool
    })
    .await;
    h.shared
        .restart
        .reconcile_done
        .store(true, Ordering::SeqCst);
    h.cache_relay_transport();
    Runtime {
        h,
        _db: db.expect("a database under the harness lock"),
    }
}

impl Runtime {
    async fn finish(&self) {
        let channel = ChannelId::new(CHANNEL_ID);
        let context = crate::services::discord::queue_persistence_context;
        let persistence = context(&self.h.shared, &ProviderKind::Claude, channel);
        self.h.shared.mailbox(channel).clear(persistence).await;
    }

    async fn hold_mailbox(&self) {
        assert!(
            crate::services::discord::mailbox_try_start_turn_kinded(
                &self.h.shared,
                ChannelId::new(CHANNEL_ID),
                Arc::new(CancelToken::new()),
                serenity::UserId::new(USER_ID),
                MessageId::new(CHANNEL_ID + 10),
                ActiveTurnKind::Background,
            )
            .await
        );
    }

    async fn queue(&self) -> Vec<String> {
        self.h
            .queue_items()
            .await
            .iter()
            .map(|item| item.text.clone())
            .collect()
    }

    fn posts(&self) -> usize {
        self.h.messages().len()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_redelivered_injected_message_ends_at_the_lookup_pg() {
    let rt = runtime().await;
    let _gate = hook::open_gate(CHANNEL_ID);
    let channel = ChannelId::new(CHANNEL_ID);
    let mut observed = Vec::new();
    for case in ["restarted", "idle", "held"] {
        if case == "held" {
            rt.hold_mailbox().await;
        }
        let message = MessageId::new(fresh_id());
        dispatched::record_joined(&ProviderKind::Claude, channel, message).unwrap();
        rt.h.deliver_user_message(message.get(), "status?")
            .await
            .unwrap();
        observed.push((case, rt.posts()));
    }
    let left = (rt.queue().await, rt.h.checkpoint());
    let none = [("restarted", 0), ("idle", 0), ("held", 0)];
    rt.finish().await;
    assert_eq!((observed, left), (none.to_vec(), (vec![], None)));
}

use super::*;
use crate::services::discord::health::register_inject_runtime;
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::{ActiveTurnKind, v2_queue};

const ACTIVE: u64 = 8_000_000_000_000_849_700;
const ITEMS: [(u64, u64, bool); 3] = [
    (7, 8_000_000_000_000_849_701, false),
    (9, 8_000_000_000_000_849_702, true),
    (1, 8_000_000_000_000_849_703, false),
];

struct Rig {
    registry: Arc<HealthRegistry>,
    shared: Arc<SharedData>,
    channel: ChannelId,
    token: Arc<CancelToken>,
}

/// A V2 mailbox mid-turn on `ACTIVE`, with a user, a bot and a synthetic input waiting.
async fn busy_rig(channel: u64, pool: Option<sqlx::PgPool>) -> Rig {
    let registry = Arc::new(HealthRegistry::new());
    let shared = register_inject_runtime(&registry, &[channel], pool).await;
    let _ = shared.http.cached_bot_token.set("Bot test-token".into());
    let channel = ChannelId::new(channel);
    let persistence = queue_persistence_context(&shared, &ProviderKind::Claude, channel);
    let (path, namespace) = v2_queue(&persistence, channel).unwrap();
    let handle = shared.mailbox(channel);
    handle.v2_adopt(path, namespace).await.unwrap();
    let token = Arc::new(CancelToken::new());
    let (owner, active) = (UserId::new(7), MessageId::new(ACTIVE));
    let kind = ActiveTurnKind::UserOrAgent;
    let start =
        handle.try_start_turn_adopting(token.clone(), owner, active, kind, None, persistence);
    assert!(start.await.started);
    for (author, id, bot) in ITEMS {
        let item = serde_json::from_value(serde_json::json!({"author_id": author,
            "author_is_bot": bot, "message_id": id, "source_message_ids": [id],
            "channel_id": channel.get(), "queued_generation": 5, "text": format!("input {id}")}));
        let context = serde_json::json!({"origin": "headless"});
        let admitted =
            handle.v2_admit_ticket_with_context(item.unwrap(), format!("t-{id}"), context);
        admitted.await.unwrap();
    }
    Rig {
        registry,
        shared,
        channel,
        token,
    }
}

impl Rig {
    async fn ids(&self) -> Vec<u64> {
        let inputs = self.registry.waiting_inputs(self.channel, None).await;
        let Ok((_, inputs)) = inputs else {
            panic!("waiting inputs unreadable")
        };
        inputs.iter().map(|input| input.message_id).collect()
    }

    async fn cancel(&self, target: Option<u64>) -> WaitingCancelReport {
        let target = target.map(MessageId::new);
        let report = self
            .registry
            .cancel_waiting_inputs(self.channel, None, target)
            .await;
        report.unwrap_or_else(|_| panic!("cancel refused"))
    }

    /// Message IDs that got the 🚫 queue-exit reaction.
    fn banned(&self) -> Vec<u64> {
        let ops = self.shared.turn_view_reconciler.ops().into_iter();
        let ops =
            ops.filter(|op| op.target.channel_id == self.channel && op.add && op.emoji == '🚫');
        ops.map(|op| op.target.message_id.get()).collect()
    }

    async fn assert_turn_runs(&self) {
        let snapshot = self.shared.mailbox(self.channel).snapshot().await;
        assert!(
            !self
                .token
                .cancelled
                .load(std::sync::atomic::Ordering::SeqCst)
        );
        assert_eq!(
            snapshot.active_user_message_id,
            Some(MessageId::new(ACTIVE))
        );
    }
}

/// The HTTP cancel removes exactly what `/cancel-queued`'s functions remove, with the same 🚫
/// reactions, and leaves the running turn alone, on a tmux channel and on a Herdr channel.
#[tokio::test(flavor = "current_thread")]
async fn http_cancel_matches_the_slash_command_on_both_hosts() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let [(_, user, _), (_, bot, _), (_, synthetic, _)] = ITEMS;
    for (herdr, base) in [(false, 7_849_710), (true, 7_849_720)] {
        let _host = crate::services::turn_host::force_switch_for_test(Some(herdr));
        let (api, slash) = (busy_rig(base, None).await, busy_rig(base + 1, None).await);

        let (provider, listed) = api
            .registry
            .waiting_inputs(api.channel, None)
            .await
            .ok()
            .unwrap();
        assert_eq!(provider.as_deref(), Some("claude"));
        let listed: Vec<_> = (listed.iter())
            .map(|input| (input.message_id, input.author_kind, input.source))
            .collect();
        let expected = [(synthetic, "synthetic"), (bot, "bot"), (user, "user")];
        assert_eq!(
            listed,
            expected.map(|(id, kind)| (id, kind, "queued")),
            "herdr={herdr}"
        );

        let one = api.cancel(Some(bot)).await;
        assert_eq!(
            (one.outcome, one.removed_count, one.remaining),
            ("cancelled", 1, Some(2))
        );
        assert_eq!(one.removed[0].message_id, bot);
        let shared = &slash.shared;
        let removed = mailbox_cancel_queued_primary_message(
            shared,
            &ProviderKind::Claude,
            slash.channel,
            MessageId::new(bot),
        );
        assert!(removed.await.removed.is_some());
        assert_eq!(api.ids().await, [synthetic, user]);
        assert_eq!(slash.ids().await, api.ids().await);
        assert_eq!((api.banned(), slash.banned()), (vec![bot], vec![bot]));

        for gone in [bot, 8_000_000_000_000_849_799, ACTIVE] {
            let none = api.cancel(Some(gone)).await;
            assert_eq!(
                (none.outcome, none.removed_count, none.remaining),
                ("not_waiting", 0, Some(2))
            );
        }

        let all = api.cancel(None).await;
        let cleared =
            mailbox_cancel_all_waiting(shared, &ProviderKind::Claude, slash.channel).await;
        assert_eq!(
            (all.outcome, all.removed_count, all.remaining),
            ("cancelled", 2, Some(0))
        );
        assert_eq!(
            all.removed_count,
            cleared.queued.len() + cleared.retained.len()
        );
        assert!(api.ids().await.is_empty() && slash.ids().await.is_empty());
        assert_eq!(
            (api.banned(), slash.banned()),
            (vec![bot, user], vec![bot, user])
        );
        api.assert_turn_runs().await;
        slash.assert_turn_runs().await;
    }
}

/// Every input a queued-input cancel removes leaves a `cancel_queue_discard` row.
#[tokio::test(flavor = "current_thread")]
async fn queued_input_cancel_records_cancel_queue_discard_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let rig = busy_rig(7_849_730, Some(pool.clone())).await;
    rig.cancel(Some(ITEMS[0].1)).await;
    rig.cancel(None).await;
    let sql = "SELECT message_id FROM relay_dead_letter WHERE kind = 'cancel_queue_discard' \
               AND channel_id = $1 ORDER BY message_id";
    let rows: Vec<String> = sqlx::query_scalar(sql)
        .bind(rig.channel.get().to_string())
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows, ITEMS.map(|item| item.1.to_string()));
    rig.assert_turn_runs().await;
    pool.close().await;
    db.drop().await;
}

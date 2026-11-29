//! The REST input policy may pick a runtime only for a fenced input-not-sent custody notice whose
//! provider is known; every other notice and the direct relays keep the channel-owner selection.

use super::drain_message_outbox_once;
use crate::services::discord::custody_owner_test_support::{
    OwnerRoot, ThreadDiscord, boot_notice_pass, install_standby_runtime, seed_input_episode,
};
use crate::services::discord::health::HealthRegistry;
use crate::services::message_outbox::{self, OutboxMessage};
use sqlx::PgPool;
use std::sync::Arc;

const T1: u64 = 72_281_020;
const T2: u64 = 72_281_021;
const P: u64 = 72_281_022;
const SESSION: &str = "fixture-host:AgentDesk-claude-custody-scope-cc";

async fn standby_allowing(channel: u64, pool: &PgPool) -> Arc<HealthRegistry> {
    let registry = Arc::new(HealthRegistry::new());
    install_standby_runtime(&registry, "claude", vec![channel], None, Some(pool.clone())).await;
    registry
}

/// Status, retry count and error text of one row.
async fn state(pool: &PgPool, id: i64) -> (String, i64, String) {
    sqlx::query_as(
        "SELECT status, retry_count, COALESCE(error, '') FROM message_outbox WHERE id=$1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn id_where(pool: &PgPool, filter: &str, value: &str) -> i64 {
    let query = format!("SELECT id FROM message_outbox WHERE {filter} = $1");
    sqlx::query_scalar(&query)
        .bind(value)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn other_notices(pool: &PgPool) -> [i64; 3] {
    let target = format!("channel:{T1}");
    let output = message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &target,
            content: "⚠️ 이 턴 출력 일부가 전달되지 않았을 수 있음.\n보존본: `fixture`",
            bot: "notify",
            source: "boot_custody_notice",
            reason_code: Some("boot_custody.notice"),
            session_key: Some("boot_custody/claude/output-fixture"),
        },
    );
    let output = output.await.unwrap();
    sqlx::query("UPDATE message_outbox SET custody_notice_validated = TRUE WHERE id = $1")
        .bind(output)
        .execute(pool)
        .await
        .unwrap();
    let reason = "lifecycle.context_compacted";
    let lifecycle = message_outbox::enqueue_lifecycle_notification_pg(
        pool,
        &target,
        Some(SESSION),
        reason,
        "🧹 compacted",
    );
    assert!(lifecycle.await.unwrap());
    let mut tx = pool.begin().await.unwrap();
    let completion = OutboxMessage {
        target: &target,
        content: "✅ fixture queue done",
        bot: "notify",
        source: "system",
        reason_code: None,
        session_key: Some(SESSION),
    };
    let completion = message_outbox::enqueue_session_notice_pg_on_tx(&mut tx, completion);
    let completion = completion.await.unwrap();
    tx.commit().await.unwrap();
    [
        output,
        id_where(pool, "reason_code", reason).await,
        completion,
    ]
}

#[tokio::test]
async fn custody_selection_is_scoped_to_fenced_input_notice_pg() {
    let env = OwnerRoot::new();
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::try_create(
        "adk_custody_scope",
        "fenced custody input notice selection",
    )
    .await
    .expect("custody selection contracts require real isolated PostgreSQL; never skip");
    let pool = db.connect_and_migrate().await;
    seed_input_episode(&env, T1);
    seed_input_episode(&env, T2);
    assert_eq!(boot_notice_pass(&env, &pool).await, 2);
    let unhinted = id_where(&pool, "target", &format!("channel:{T1}")).await;
    let hinted = id_where(&pool, "target", &format!("channel:{T2}")).await;
    // A conflicting agent channel mapping leaves the provider unknown.
    sqlx::query(
        "UPDATE message_outbox SET session_notice = jsonb_set(session_notice, '{provider_hint}', 'null')
          WHERE id = $1",
    )
    .bind(unhinted)
    .execute(&pool)
    .await
    .unwrap();
    let others = other_notices(&pool).await;
    let discord = ThreadDiscord::new(&[T1, T2], P, "p-fixture-cc").await;
    let parent_only = standby_allowing(P, &pool).await;
    let shared = Arc::new(pool.clone());
    drain_message_outbox_once(&shared, &parent_only, "custody-scope").await;
    let first_posts = discord.posts();
    let (sent, unhinted_failure) = (state(&pool, hinted).await, state(&pool, unhinted).await);
    let mut others_after = Vec::new();
    for id in others {
        others_after.push(state(&pool, id).await);
    }
    let channel = poise::serenity_prelude::ChannelId::new(T1);
    let relay = crate::services::discord::session_notice::provider_http(
        parent_only.as_ref(),
        &crate::services::provider::ProviderKind::Claude,
        channel,
    );
    let relay = relay.await.map(drop);
    sqlx::query("UPDATE message_outbox SET next_attempt_at = NULL WHERE id = $1")
        .bind(unhinted)
        .execute(&pool)
        .await
        .unwrap();
    let explicit = standby_allowing(T1, &pool).await;
    drain_message_outbox_once(&shared, &explicit, "custody-scope-explicit").await;
    let (all_posts, unhinted_after) = (discord.posts(), state(&pool, unhinted).await);
    drop(shared);
    pool.close().await;
    db.drop().await;

    assert_eq!(first_posts, [format!("/channels/{T2}/messages")], "4''-a");
    assert_eq!(sent.0, "sent", "4''-a");
    for (status, retries, error) in &others_after {
        assert_eq!((status.as_str(), *retries), ("pending", 1), "4''-c {error}");
        assert!(error.starts_with("503 "), "4''-c {error}");
    }
    let expected = format!("channel provider runtime unavailable or ambiguous: claude on {T1}");
    assert_eq!(relay, Err(expected), "4''-b");
    assert_eq!(
        (unhinted_failure.0.as_str(), unhinted_failure.1),
        ("pending", 1)
    );
    assert!(
        unhinted_failure.2.contains("found 0"),
        "4''-d {}",
        unhinted_failure.2
    );
    let second = [
        format!("/channels/{T2}/messages"),
        format!("/channels/{T1}/messages"),
    ];
    assert_eq!(all_posts, second, "4''-d explicit owner");
    assert_eq!(unhinted_after.0, "sent", "4''-d explicit owner");
}

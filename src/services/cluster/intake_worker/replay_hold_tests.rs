//! Replay authority remains in PostgreSQL when a worker or its in-memory runtime is replaced.
use crate::config::Config;
use crate::db::intake_outbox::{
    InsertPendingPayload, claim_pending_for_target_except, insert_pending,
};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::cluster::intake_worker::{TickOutcome, run_intake_worker_tick, test_executor};
use crate::services::cluster::{node_registry, readiness};
use crate::services::discord::health::owner_runtime_for_tests;
use sqlx::PgPool;
use std::time::Duration;
use test_executor::{Checkpoint, has_pending_worker_candidate, wait_for_intake_work};

const WORKER: &str = "replay-worker";

async fn fixture_pool(fixture: &TestPostgresDb) -> PgPool {
    let pool = fixture.connect_and_migrate().await;
    let version: String = sqlx::query_scalar("SELECT version()")
        .fetch_one(&pool)
        .await
        .expect("real PostgreSQL must answer before worker replay assertions");
    eprintln!("replay worker real-PG fixture: {version}");
    pool
}

async fn seed_agent(pool: &PgPool) {
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_id) VALUES ('replay-agent', 'Test', 'claude', 'unused')")
        .execute(pool)
        .await
        .unwrap();
}

fn payload(channel: u64, message: u64, target: &str) -> InsertPendingPayload {
    InsertPendingPayload {
        target_instance_id: target.into(),
        forwarded_by_instance_id: "replay-leader".into(),
        required_labels: serde_json::json!([]),
        execution_requirements: serde_json::json!({}),
        attachment_refs: serde_json::json!([]),
        channel_id: channel.to_string(),
        user_msg_id: message.to_string(),
        replay_source_message_ids: None,
        request_owner_id: "100".into(),
        request_owner_name: Some("Tester".into()),
        user_text: "preserve the original request".into(),
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: "standard".into(),
        merge_consecutive: false,
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: false,
        agent_id: "replay-agent".into(),
        provider: "claude".into(),
    }
}

async fn receipt(pool: &PgPool, channel: u64, sources: &[u64], disposition: &str) -> i64 {
    let sources: Vec<String> = sources.iter().map(u64::to_string).collect();
    sqlx::query_scalar(
        "INSERT INTO intake_outbox (
            target_instance_id, forwarded_by_instance_id, channel_id, user_msg_id,
            request_owner_id, user_text, turn_kind, agent_id, provider, status,
            replay_only, replay_disposition, replay_source_message_ids, replay_request_key,
            replay_hold_reason, replay_preserved
         ) VALUES ('receipt-only', 'replay-leader', $1, $2, '100',
                   'preserve the original request', 'standard', 'replay-agent', 'claude',
                   'unknown', TRUE, $3, $4, $5, 'classified partial output',
                   '{\"partial_text\":\"keep this result\",\"delivery_owed\":true}'::JSONB)
         RETURNING id",
    )
    .bind(channel.to_string())
    .bind(&sources[0])
    .bind(disposition)
    .bind(&sources)
    .bind(format!("worker-replay-{channel}-{}", sources[0]))
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn replay_hold_committed_after_worker_claim_blocks_accept_and_provider_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture_pool(&fixture).await;
    seed_agent(&pool).await;
    let channel = 6_008_620;
    let message = channel * 10;
    let receipt = receipt(&pool, channel, &[message], "registered_not_started").await;
    let row = insert_pending(&pool, &payload(channel, message, WORKER), 1, None)
        .await
        .unwrap();
    let (_registry, shared) = owner_runtime_for_tests::registered("claude").await;
    let held_pool = pool.clone();
    let _hook = test_executor::hook(Box::new(move |seen| {
        let pool = held_pool.clone();
        Box::pin(async move {
            if seen == Checkpoint::AfterClaim {
                sqlx::query("UPDATE intake_outbox SET replay_disposition='withheld' WHERE id=$1")
                    .bind(receipt)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        })
    }));
    let recorder = test_executor::record();
    let outcome = run_intake_worker_tick(
        &pool,
        &shared,
        WORKER,
        "claude",
        "race-owner",
        &|| false,
        crate::krx_services_tests::intake_worker_executor_tests::PORT,
    )
    .await;
    assert_eq!(
        outcome.unwrap(),
        TickOutcome::LostClaimBeforeAccept,
        "a committed hold refuses accept and rollback without weakening authority"
    );
    let state: (String, Option<String>, bool, bool, String) = sqlx::query_as(
        "SELECT status::TEXT, claim_owner, accepted_at IS NULL, spawned_at IS NULL, user_text
           FROM intake_outbox WHERE id=$1",
    )
    .bind(row)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        state,
        (
            "claimed".into(),
            Some("race-owner".into()),
            true,
            true,
            "preserve the original request".into()
        )
    );
    let held_receipt: (String, String, serde_json::Value) = sqlx::query_as(
        "SELECT status::TEXT, replay_disposition, replay_preserved
           FROM intake_outbox WHERE id=$1",
    )
    .bind(receipt)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(held_receipt.0, "unknown");
    assert_eq!(held_receipt.1, "withheld");
    assert_eq!(held_receipt.2["partial_text"], "keep this result");
    assert_eq!(held_receipt.2["delivery_owed"], true);
    assert!(
        recorder.channels().is_empty(),
        "no provider executes after the hold commits"
    );
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn committed_intake_enqueue_wakes_an_empty_worker_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture_pool(&fixture).await;
    seed_agent(&pool).await;
    let mut wakeup = crate::services::discord::pg_wakeup::subscribe_intake(&pool, WORKER, "claude");
    tokio::time::timeout(Duration::from_secs(5), wakeup.changed())
        .await
        .expect("LISTEN must finish bootstrapping");
    let wrong_target = payload(6_008_622, 60_086_220, "another-worker");
    insert_pending(&pool, &wrong_target, 1, None).await.unwrap();
    let mut wrong_provider = payload(6_008_623, 60_086_230, WORKER);
    wrong_provider.provider = "codex".into();
    insert_pending(&pool, &wrong_provider, 1, None)
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), wakeup.changed())
            .await
            .is_err()
    );
    let row = insert_pending(&pool, &payload(6_008_621, 60_086_210, WORKER), 1, None)
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(1),
        wait_for_intake_work(
            wakeup.changed(),
            &|| false,
            Duration::from_millis(250),
            crate::services::discord::pg_wakeup::FALLBACK,
        ),
    )
    .await
    .expect("committed enqueue must wake the idle worker");
    let held = [6_008_621u64.to_string()];
    assert!(
        claim_pending_for_target_except(&pool, WORKER, "claude", "wake-worker", &held)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        has_pending_worker_candidate(&pool, WORKER, "claude")
            .await
            .unwrap()
    );
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM intake_outbox WHERE id = $1 FOR UPDATE")
        .bind(row)
        .execute(&mut *lock)
        .await
        .unwrap();
    assert!(
        claim_pending_for_target_except(&pool, WORKER, "claude", "wake-worker", &[])
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        has_pending_worker_candidate(&pool, WORKER, "claude")
            .await
            .unwrap()
    );
    lock.rollback().await.unwrap();
    let claimed = claim_pending_for_target_except(&pool, WORKER, "claude", "wake-worker", &[])
        .await
        .unwrap()
        .expect("the committed row is ready to claim");
    assert_eq!(claimed.id, row);
    assert!(
        !has_pending_worker_candidate(&pool, WORKER, "claude")
            .await
            .unwrap()
    );
    drop(wakeup);
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn first_worker_poll_publishes_readiness_for_peer_placement_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture_pool(&fixture).await;
    let worker = "boot-placement-node-b";
    let provider = "boot-placement";
    let _probe = readiness::ScopedExecutionProbe::install(&[(provider, true)]);
    let mut config = Config::default();
    config.cluster.instance_id = Some(worker.into());
    node_registry::register_boot_for_tests(&pool, &config, config.cluster.role)
        .await
        .unwrap();
    let peer_view = async || {
        let nodes = node_registry::list_worker_nodes(&pool, 60).await.unwrap();
        let node = nodes
            .into_iter()
            .find(|node| node["instance_id"] == worker)
            .unwrap();
        (
            !node["capabilities"]["execution_readiness"].is_null(),
            node["capabilities"]["intake_poller"]
                .get(provider)
                .is_some(),
        )
    };
    let before_first_poll = peer_view().await;
    let (_registry, shared) = owner_runtime_for_tests::registered("claude").await;
    let tick = run_intake_worker_tick(
        &pool,
        &shared,
        worker,
        provider,
        "boot-placement-owner",
        &|| false,
        crate::krx_services_tests::intake_worker_executor_tests::PORT,
    )
    .await;
    let after_first_poll = peer_view().await;
    pool.close().await;
    fixture.drop().await;
    assert_eq!(before_first_poll, (true, false));
    assert_eq!(tick.unwrap(), TickOutcome::QueueEmpty);
    assert_eq!(after_first_poll, (true, true));
}

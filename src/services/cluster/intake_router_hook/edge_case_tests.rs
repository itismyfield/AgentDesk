//! Cross-boundary regressions for per-agent placement; every fixture is an isolated DB.
use super::pg_tests::{
    ctx_for_channel, seed_agent_with_preference, seed_worker_node_with_capabilities,
};
use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::cluster::execution_requirements::tests::ready_node;
use serde_json::{Value, json};
use std::sync::Arc;

fn capabilities(id: &str, os: &str) -> Value {
    let mut caps = ready_node(id, os)["capabilities"].clone();
    caps["execution_capacity"] = json!({"version":1,"slots":1});
    caps
}

async fn fixture(channel: &str) -> (TestPostgresDb, PgPool) {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    seed_agent_with_preference(&pool, "edge-agent", channel, json!([])).await;
    sqlx::query("UPDATE agents SET default_execution_node_id='win-primary', execution_requirements=$1 WHERE id='edge-agent'")
        .bind(json!({"os":["windows"],"backends":["process"]}))
        .execute(&pool).await.unwrap();
    for (id, os) in [
        ("leader-1", "macos"),
        ("win-primary", "windows"),
        ("win-backup", "windows"),
    ] {
        seed_worker_node_with_capabilities(&pool, id, json!([]), "online", capabilities(id, os))
            .await;
    }
    (fixture, pool)
}

fn forwarded(decision: IntakeRouterDecision, target: &str) -> i64 {
    match decision {
        IntakeRouterDecision::Forwarded {
            target_instance_id,
            outbox_id,
            ..
        } => {
            assert_eq!(target_instance_id, target);
            outbox_id
        }
        other => panic!("expected {target}, got {other:?}"),
    }
}

async fn complete(pool: &PgPool, id: i64) {
    sqlx::query("UPDATE intake_outbox SET status='done', completed_at=now() WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn duplicate_message_race_and_replay_after_primary_change_do_not_execute_twice_pg() {
    let (fixture, pool) = fixture("9400").await;
    let barrier = Arc::new(tokio::sync::Barrier::new(8));
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let pool = pool.clone();
        let barrier = barrier.clone();
        jobs.spawn(async move {
            let ctx = ctx_for_channel(IntakeRoutingMode::Enforce, "9400");
            barrier.wait().await;
            try_route_intake(&pool, &ctx).await
        });
    }
    let mut row = None;
    let mut duplicates = 0;
    while let Some(result) = jobs.join_next().await {
        match result.unwrap() {
            IntakeRouterDecision::Forwarded { outbox_id, .. } => {
                assert!(row.replace(outbox_id).is_none());
            }
            IntakeRouterDecision::SkippedDuplicate { .. } => duplicates += 1,
            other => {
                panic!("duplicate must not execute locally or create another route: {other:?}")
            }
        }
    }
    assert_eq!(duplicates, 7);
    complete(&pool, row.unwrap()).await;
    sqlx::query("UPDATE agents SET default_execution_node_id='win-backup' WHERE id='edge-agent'")
        .execute(&pool)
        .await
        .unwrap();
    let ctx = ctx_for_channel(IntakeRoutingMode::Enforce, "9400");
    assert!(matches!(
        try_route_intake(&pool, &ctx).await,
        IntakeRouterDecision::SkippedDuplicate { .. }
    ));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM intake_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    pool.close().await;
    fixture.drop().await;
}

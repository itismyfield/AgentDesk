//! Cross-boundary regressions for per-agent placement; every fixture is an isolated DB.
use super::pg_tests::{
    ctx_for_channel, seed_agent_with_preference, seed_worker_node_with_capabilities,
};
use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::cluster::execution_requirements::tests::ready_node;
use serde_json::{Value, json};
use std::sync::Arc;

#[test]
fn open_route_precheck_preserves_the_fence_in_enforce_and_observe() {
    use IntakeRoutingMode::{Enforce, Observe};
    use ResolvedSessionOwner::{LiveForeign, LiveLocal, NoOwner};

    for (mode, resolved_owner, age) in [
        (Enforce, LiveLocal, Some(17_u32)),
        (Enforce, NoOwner, None),
        (Observe, LiveForeign, Some(17)),
        (Observe, NoOwner, None),
    ] {
        let row = |message: &str| {
            Ok(Some((
                41,
                "worker".to_owned(),
                message.to_owned(),
                IntakeOutboxStatus::Claimed,
                age.map(i64::from),
            )))
        };
        let reason = IntakeBlockedReason::RoutingDependencyFailed {
            detail: format!("open route lookup: {}", sqlx::Error::RowNotFound),
        };
        for (lookup, enforced, observed) in [
            (
                row("current"),
                Some(IntakeRouterDecision::SkippedDuplicate { resolved_owner }),
                Some(ObservedIntakeOutcome::WouldSkipDuplicate { resolved_owner }),
            ),
            (
                row("earlier"),
                Some(IntakeRouterDecision::DeferredOpenRoute {
                    target_instance_id: "worker".to_owned(),
                    open_route_id: Some(41),
                    open_route_status: Some(IntakeOutboxStatus::Claimed),
                    open_route_age_secs: age.map(u64::from),
                    resolved_owner,
                }),
                Some(ObservedIntakeOutcome::WouldDeferOpenRoute {
                    target_instance_id: "worker".to_owned(),
                    resolved_owner,
                }),
            ),
            (Ok(None), None, None),
            (
                Err(sqlx::Error::RowNotFound),
                Some(IntakeRouterDecision::Blocked {
                    reason: reason.clone(),
                }),
                Some(ObservedIntakeOutcome::WouldBlock { reason }),
            ),
        ] {
            let expected = if mode == Observe {
                observed.map(|outcome| IntakeRouterDecision::Observed { outcome })
            } else {
                enforced
            };
            assert_eq!(
                model::open_route_precheck(lookup, "current", resolved_owner, mode),
                expected,
                "{mode:?}"
            );
        }
    }
}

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

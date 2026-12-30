use crate::db::intake_outbox::owner_fence_pg_tests::{move_owner, owners, seed, snapshot};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::cluster::intake_worker::*;
use serde_json::Value;
use std::sync::Arc;
use std::sync::Mutex;
use test_executor::Checkpoint;

async fn transfer_at(point: Checkpoint, fail: bool, channel: u64) {
    let pg = TestPostgresDb::create().await;
    let pool = pg.connect_and_migrate().await;
    let id = seed(&pool, &channel.to_string(), "pending", true).await;
    let (_registry, shared) =
        crate::services::chat::status::owner_runtime_for_tests::registered("claude").await;
    let at_boundary = Arc::new(Mutex::new(None::<(Value, Value)>));
    let (captured, p) = (at_boundary.clone(), pool.clone());
    let _hook = test_executor::hook(Box::new(move |seen| {
        let (captured, p) = (captured.clone(), p.clone());
        Box::pin(async move {
            if seen == point {
                move_owner(&p, &channel.to_string(), "successor").await;
                *captured.lock().unwrap() = Some((
                    snapshot(&p, id).await,
                    owners(&p, &channel.to_string()).await,
                ));
            }
        })
    }));
    let recorder = test_executor::record();
    if fail {
        test_executor::fail_execution();
    }
    let outcome = run_intake_worker_tick(
        &pool,
        &shared,
        "fence-worker",
        "claude",
        "token",
        &|| false,
        crate::krx_services_tests::intake_worker_executor_tests::PORT,
    )
    .await
    .unwrap();
    let (before, successor) = at_boundary
        .lock()
        .unwrap()
        .clone()
        .expect("real tick checkpoint reached");
    assert_eq!(
        snapshot(&pool, id).await,
        before,
        "tick must reject all stale writes, including fallback rearm"
    );
    assert_eq!(owners(&pool, &channel.to_string()).await, successor);
    if point == Checkpoint::FinalDb {
        assert_eq!(recorder.channels(), vec![channel]);
        assert_eq!(outcome, TickOutcome::Processed);
        assert_eq!(before["status"], "spawned");
    } else {
        assert!(recorder.channels().is_empty());
        assert_eq!(outcome, TickOutcome::LostClaimBeforeAccept);
        assert_eq!(before["status"], "claimed");
    }
    pool.close().await;
    pg.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn owner_fence_tick_after_claim_transfer_never_executes_pg() {
    transfer_at(Checkpoint::AfterClaim, false, 47_770_101).await;
}
#[tokio::test(flavor = "current_thread")]
async fn owner_fence_tick_final_done_preserves_stale_row_pg() {
    transfer_at(Checkpoint::FinalDb, false, 47_770_103).await;
    transfer_at(Checkpoint::FinalDb, true, 47_770_104).await;
}

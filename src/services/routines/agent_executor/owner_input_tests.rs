use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::discord::health::reserve_headless_agent_turn;
use crate::services::discord::health::routine_ports::build_routine_agent_executor;
use crate::services::routines::agent_executor::owner_hook_tests::{OWNER, ReservedStart, STARTS};
use crate::services::routines::agent_executor::test_access;
use crate::services::routines::agent_executor::*;
use crate::services::routines::store::{NewRoutine, RoutineStore, RunningAgentRoutineRun};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

/// The executor's scripted starts: `false` refuses before admission, `true` hands the owner a
/// turn reserved here on channel 7272.
pub(super) fn starts(
    script: impl IntoIterator<Item = bool>,
) -> RefCell<VecDeque<Option<ReservedStart>>> {
    let reserved = || {
        settled_generation();
        let channel = poise::serenity_prelude::ChannelId::new(7272);
        let turn_id = reserve_headless_agent_turn(channel).turn_id().to_string();
        ReservedStart {
            turn_id,
            channel: channel.get(),
        }
    };
    RefCell::new(
        script
            .into_iter()
            .map(|admit| admit.then(reserved))
            .collect(),
    )
}

/// The isolated runtime root's process generation, so a synthetic original is admissible.
pub(super) fn settled_generation() {
    let path = crate::services::discord::runtime_store::generation_path().unwrap();
    if !path.exists() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "5").unwrap();
    }
}

async fn owner() -> (
    crate::services::turn_orchestrator::ChannelMailboxHandle,
    std::path::PathBuf,
) {
    crate::services::discord::health::runtime_registry::install_owner_actor();
    let registry = crate::services::turn_orchestrator::ChannelMailboxRegistry::default();
    let handle = registry.handle(poise::serenity_prelude::ChannelId::new(7272));
    let path = crate::services::discord::runtime_store::discord_pending_queue_root()
        .unwrap()
        .join("routine-tests.json");
    handle
        .v2_adopt(path.clone(), "routine-tests".into())
        .await
        .unwrap();
    (handle, path)
}

async fn scenario(retry: bool, fallback: bool) {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (handle, path) = owner().await;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents(id,name,provider,discord_channel_cc) VALUES('primary','Primary','claude','7272'),('fallback','Fallback','claude','7273')").execute(&pool).await.unwrap();
    let store =
        RoutineStore::new_with_timezone_and_checkpoint_limit(Arc::new(pool.clone()), "UTC", 262144);
    store
        .attach_routine(NewRoutine {
            agent_id: Some("primary".into()),
            fallback_agent_id: Some("fallback".into()),
            max_retries: Some(0),
            script_ref: "accepted.js".into(),
            name: "accepted".into(),
            status: None,
            execution_strategy: "fresh".into(),
            schedule: None,
            next_due_at: Some(Utc::now() - Duration::minutes(1)),
            checkpoint: Some(json!({"old":true})),
            discord_thread_id: None,
            timeout_secs: Some(1),
        })
        .await
        .unwrap();
    let claimed = store.claim_due_runs(1).await.unwrap().pop().unwrap();
    let run_id = claimed.run_id.clone();
    let executor = build_routine_agent_executor(Arc::new(pool.clone()), None, 1);
    let mut steps = VecDeque::new();
    if fallback {
        steps.push_back(false);
    }
    steps.push_back(true);
    OWNER
        .scope(
            handle,
            STARTS.scope(starts(steps), async {
                if retry {
                    store.schedule_agent_retry(&run_id, Utc::now()-Duration::seconds(1),
                Some(json!({"status":"retry_scheduled","prompt":"work","checkpoint":{"new":true}})),
                "previous failure",Some("primary"),"primary").await.unwrap();
                    let result = executor.poll_agent_runs(&store, 10, false).await.unwrap();
                    assert_eq!(result.len(), 1);
                    assert_eq!(result[0].status, "running");
                } else {
                    let result = executor
                        .start_agent_run(
                            &store,
                            claimed,
                            "work".into(),
                            None,
                            Some(json!({"new":true})),
                            None,
                            None,
                            false,
                        )
                        .await
                        .unwrap();
                    assert_eq!(result.status, "running");
                }
                assert!(STARTS.with(|s| s.borrow().is_empty()));
            }),
        )
        .await;
    let row: (String, Option<chrono::DateTime<Utc>>, Option<String>) = sqlx::query_as(
        "SELECT status,finished_at,owned_tmux_session FROM routine_runs WHERE id=$1",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row, ("running".into(), None, None));
    let checkpoint:Option<Value>=sqlx::query_scalar("SELECT checkpoint FROM routines WHERE id=(SELECT routine_id FROM routine_runs WHERE id=$1)")
        .bind(&run_id).fetch_one(&pool).await.unwrap();
    assert_eq!(checkpoint, Some(json!({"old":true})));
    let snapshot: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(snapshot["admission_sequence"], 1);
    if fallback {
        let attempts: Value = sqlx::query_scalar("SELECT attempts FROM routine_runs WHERE id=$1")
            .bind(&run_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(
            test_access::attempts_include_fallback(&attempts),
            "owner attempts must preserve fallback metadata"
        );
        assert_eq!(
            attempts.as_array().unwrap().last().unwrap()["agent_id"],
            "fallback"
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn accepted_primary_does_not_complete_or_readmit_pg() {
    scenario(false, false).await;
}

#[path = "owner_custody_tests.rs"]
mod custody_tests;

#[path = "owner_review_tests.rs"]
mod review_tests;

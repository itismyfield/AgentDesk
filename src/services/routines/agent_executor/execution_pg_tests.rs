//! A deferred process run keeps its durable execution mode across executor config changes.
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::health::routine_ports::build_routine_agent_executor;
use crate::services::routines::store::{NewRoutine, RoutineStore};
use chrono::{Duration, Utc};
use serde_json::Value;
use std::sync::Arc;

#[tokio::test(flavor = "current_thread")]
async fn deferred_process_run_keeps_mode_after_executor_config_changes_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_cc) VALUES ('process-agent', 'process agent', 'claude', '6551001')")
        .execute(&pool).await.unwrap();
    let store = RoutineStore::new_with_timezone_and_checkpoint_limit(
        Arc::new(pool.clone()),
        "Asia/Seoul",
        256 * 1024,
    );
    let routine = store
        .attach_routine(NewRoutine {
            agent_id: Some("process-agent".into()),
            fallback_agent_id: None,
            max_retries: Some(0),
            script_ref: Some("process-test.js".into()),
            name: "process test".into(),
            status: None,
            execution_strategy: "fresh".into(),
            schedule: None,
            next_due_at: Some(Utc::now() - Duration::seconds(1)),
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: None,
        })
        .await
        .unwrap();
    let claimed = store.claim_run_now(&routine.id).await.unwrap().unwrap();
    let run_id = claimed.run_id.clone();
    let registry = Arc::new(HealthRegistry::new());
    let enabled = build_routine_agent_executor(Arc::new(pool.clone()), Some(registry.clone()), 60)
        .with_headless_fresh_agents(true);
    let outcome = enabled
        .start_agent_run(&store, claimed, "run".into(), None, None, None, None, false)
        .await
        .unwrap();
    assert_eq!(outcome.status, "deferred");
    assert_eq!(outcome.result_json.unwrap()["execution_mode"], "process");
    sqlx::query(
        "UPDATE routine_runs SET next_retry_at = NOW() - INTERVAL '1 second' WHERE id = $1",
    )
    .bind(&run_id)
    .execute(&pool)
    .await
    .unwrap();
    let disabled = build_routine_agent_executor(Arc::new(pool.clone()), Some(registry), 60);
    let outcomes = disabled.poll_agent_runs(&store, 10, false).await.unwrap();
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "deferred");
    assert_eq!(
        outcomes[0].result_json.as_ref().unwrap()["execution_mode"],
        "process"
    );
    let row: Value = sqlx::query_scalar("SELECT result_json FROM routine_runs WHERE id=$1")
        .bind(&run_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(row["execution_mode"], "process");
    pool.close().await;
    db.drop().await;
}

pub(super) fn once_script(
    root: &std::path::Path,
) -> crate::services::routines::RoutineScriptLoader {
    let check = root.join("detect.sh");
    std::fs::write(&check, "#!/bin/sh\nprintf x >> checks\nprintf A\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&check, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let script = root.join("review.js");
    std::fs::write(
        &script,
        r#"agentdesk.routines.register({
        name: "review", metadata: {check: {entrypoint: "detect.sh"}, once: true},
        tick(ctx) { return {action: "agent", prompt: ctx.trigger.stdout}; }
    });"#,
    )
    .unwrap();
    let loader = crate::services::routines::RoutineScriptLoader::new().unwrap();
    assert_eq!(loader.load_script(root, &script).unwrap(), "review.js");
    loader
}

#[cfg(unix)]
mod conditional_process {
    use super::*;
    use crate::services::discord::health::{
        HeadlessAgentTurnReservation,
        health_port::{HeadlessDmTurnStart, HeadlessTurnPort, HeadlessTurnStart},
        reserve_headless_agent_turn,
        routine_ports::build_routine_session_controller,
    };
    use crate::services::provider::ProviderKind;
    use crate::services::routines::{
        RoutineAgentExecutor,
        agent_executor::{RoutineAgentPorts, RoutineLaunchRuntime},
        discord_port::RoutineFailureAdmissionPort,
        execution_mode::{ExecutionDefinition, RoutineExecutionMode, RunnerSpec},
        run_due_tick,
    };
    use crate::services::session_host::HostLiveness;
    use crate::services::turn_orchestrator::{HeadlessTurnStartError, HeadlessTurnStartOutcome};
    use futures::future::BoxFuture;
    use poise::serenity_prelude::ChannelId;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    #[derive(Default)]
    struct Process {
        turns: AtomicUsize,
        started: tokio::sync::Notify,
    }

    impl HeadlessTurnPort for Process {
        type Reservation = HeadlessAgentTurnReservation;

        fn reserve_headless_agent_turn(&self, channel: ChannelId) -> Self::Reservation {
            reserve_headless_agent_turn(channel)
        }

        fn start_reserved_headless_agent_turn_with_owner_channel<'a>(
            &'a self,
            start: HeadlessTurnStart,
            reservation: Self::Reservation,
        ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>> {
            Box::pin(async move {
                assert_eq!(start.metadata.unwrap()["execution_mode"], "process");
                assert_eq!(start.prompt, "A");
                self.turns.fetch_add(1, SeqCst);
                self.started.notify_one();
                Ok(HeadlessTurnStartOutcome::started(
                    reservation.turn_id().to_owned(),
                    None,
                ))
            })
        }

        fn reserve_headless_agent_turn_in_dm<'a>(
            &'a self,
            _: ChannelId,
            _: u64,
            _: &'a ProviderKind,
        ) -> BoxFuture<'a, Result<(ChannelId, Self::Reservation), HeadlessTurnStartError>> {
            panic!("unexpected DM reservation")
        }

        fn start_reserved_headless_agent_turn_in_dm<'a>(
            &'a self,
            _: HeadlessDmTurnStart,
            _: Self::Reservation,
        ) -> BoxFuture<'a, Result<HeadlessTurnStartOutcome, HeadlessTurnStartError>> {
            panic!("unexpected DM launch")
        }
    }

    impl RoutineLaunchRuntime for Process {
        fn provider_registered<'a>(&'a self, _: &'a ProviderKind) -> BoxFuture<'a, bool> {
            Box::pin(async { true })
        }
    }

    impl RoutineFailureAdmissionPort for Process {
        fn admit<'a>(
            &'a self,
            _: &'a sqlx::PgPool,
            _: &'a ProviderKind,
            _: Option<u64>,
            _: &'a str,
            _: HostLiveness,
        ) -> BoxFuture<'a, bool> {
            panic!("unexpected session lookup")
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn process_once_interruption_after_start_never_reopens_detection_pg() {
        let root = crate::config::TestRuntimeRootGuard::new();
        let dirs = [root.path().to_path_buf()];
        let loader = once_script(root.path());
        let db = TestPostgresDb::create().await;
        let pool = Arc::new(db.connect_and_migrate().await);
        sqlx::query("INSERT INTO agents(id,name,provider,discord_channel_cc) VALUES('primary','Primary','claude','7272')")
            .execute(&*pool).await.unwrap();
        let store =
            RoutineStore::new_with_timezone_and_checkpoint_limit(pool.clone(), "UTC", 262144);
        let routine = store
            .attach_routine_with_execution(
                NewRoutine {
                    agent_id: Some("primary".into()),
                    fallback_agent_id: None,
                    max_retries: Some(0),
                    script_ref: Some("review.js".into()),
                    name: "review".into(),
                    status: None,
                    execution_strategy: "fresh".into(),
                    schedule: None,
                    next_due_at: Some(Utc::now() - Duration::minutes(1)),
                    checkpoint: None,
                    discord_thread_id: None,
                    timeout_secs: None,
                },
                Some(&ExecutionDefinition {
                    mode: RoutineExecutionMode::Headless,
                    runner: RunnerSpec::quickjs("review.js"),
                }),
                3,
            )
            .await
            .unwrap();
        let process = Arc::new(Process::default());
        let ports = RoutineAgentPorts {
            bot_http: Some(Arc::new(HealthRegistry::new())),
            failure_admission: process.clone(),
            owner_input: None,
            process: None,
            session_controller: build_routine_session_controller(pool.clone(), None),
        };
        let executor = RoutineAgentExecutor::new(pool.clone(), Some(process.clone()), ports, 60);
        let tick = || run_due_tick(&store, &loader, &dirs, Some(&executor), None, 1, false);
        tokio::select! {
            biased;
            result = tick() => panic!("expected interruption before confirmation: {result:?}"),
            () = process.started.notified() => {}
        }
        let (turn, hash): (String, String) = sqlx::query_as(
            "UPDATE routine_runs SET lease_expires_at=NOW()-INTERVAL '1 second'
             WHERE status='running' AND run_spec->>'conditional_once'='true'
             RETURNING turn_id,run_spec->>'conditional_hash'",
        )
        .fetch_one(&*pool)
        .await
        .unwrap();
        assert!(
            store
                .get_routine(&routine.id)
                .await
                .unwrap()
                .unwrap()
                .checkpoint
                .is_none()
        );
        assert_eq!(
            executor
                .recover_stale_running_runs(&store)
                .await
                .unwrap()
                .len(),
            1
        );
        let second = tick().await.unwrap();
        assert_eq!(process.turns.load(SeqCst), 1);
        assert_eq!(std::fs::read(root.path().join("checks")).unwrap(), b"xx");
        assert_eq!(
            second[0].result_json.as_ref().unwrap()["reason"],
            "claim_unavailable"
        );
        sqlx::query(
            "INSERT INTO session_transcripts(turn_id,assistant_message) VALUES($1,'success')",
        )
        .bind(&turn)
        .execute(&*pool)
        .await
        .unwrap();
        executor.recover_stale_running_runs(&store).await.unwrap();
        let settled = store.get_routine(&routine.id).await.unwrap().unwrap();
        assert_eq!(settled.status, "paused");
        assert_eq!(
            settled.checkpoint.unwrap()["$adk"]["detection_hashes"],
            serde_json::json!([hash])
        );
        assert!(tick().await.unwrap().is_empty());
        assert_eq!(process.turns.load(SeqCst), 1);
        pool.close().await;
        db.drop().await;
    }
}

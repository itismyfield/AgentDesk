use crate::config::TestRuntimeRootGuard;
use crate::db::dispatched_sessions::hosted_execution::{HostedRecord, HostedState};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::discord::SharedData;
use crate::services::discord::krx_session_host_test_host::hosted_termination_rig as hosted;
use crate::services::discord::session_termination::restart_recovery::{
    expected_for_restart, recover_ended,
};
use crate::services::discord::session_termination::{
    OperatorTerminate, RetiredExclusion, TerminationResult, load, probe_after_fence,
};
use sqlx::PgPool;
use std::sync::Arc;

const CHANNEL: u64 = 8_128_303;

fn rig(name: &str, alive: bool) -> Option<(hosted::P11TerminationRig, tokio::runtime::Runtime)> {
    if !hosted::in_child(&format!("{}::{name}", module_path!()), CHANNEL) {
        return None;
    }
    let rig = hosted::P11TerminationRig::boot(CHANNEL);
    if !alive {
        rig.end();
    }
    rig.thread_installer()();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(rig.thread_installer())
        .build()
        .unwrap();
    Some((rig, runtime))
}

async fn seeded(
    rig: &hosted::P11TerminationRig,
    state: HostedState,
) -> (
    TestPostgresDb,
    PgPool,
    Arc<SharedData>,
    String,
    hosted::LiveSwitches,
) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (shared, _) =
        crate::services::discord::host_teardown_fixture_test_host::runtime(&pool).await;
    let key = format!(
        "claude/{}/{}:AgentDesk-claude-restart-recovery",
        shared.token_hash,
        hosted::NODE
    );
    let switches = rig.bind(&pool, &shared.token_hash, &key, state).await;
    (db, pool, shared, key, switches)
}

async fn recover(
    pool: &PgPool,
    shared: &Arc<SharedData>,
    key: &str,
) -> Result<Option<RetiredExclusion>, TerminationResult> {
    let row = load(pool, key).await.unwrap();
    let HostedRecord::Known(record) = &row.record else {
        panic!("known record")
    };
    let expected = expected_for_restart(shared, record, None).await.unwrap();
    recover_ended(
        OperatorTerminate {
            session_key: key.into(),
            execution_nonce: record.execution_nonce.clone(),
        },
        expected,
        shared.clone(),
        pool,
    )
    .await
}

fn ended(state: HostedState, name: &str) {
    let Some((rig, runtime)) = rig(name, false) else {
        return;
    };
    runtime.block_on(async {
        let _root = TestRuntimeRootGuard::new();
        let (db, pool, shared, key, _switches) = seeded(&rig, state).await;
        rig.core
            .host()
            .create(&crate::services::session_host::model::CreateSpec {
                host_name: "other-channel",
                cwd: std::path::Path::new("/"),
                argv: &["/bin/program".into()],
                env: &[],
                idempotency_key: "other-execution",
                labels: &[],
            })
            .unwrap();
        rig.end();
        let exclusion = recover(&pool, &shared, &key)
            .await
            .unwrap()
            .expect("ended predecessor must recover");
        assert_eq!(
            hosted::row(&pool, &key).await,
            Some((HostedState::Retired, hosted::EXECUTION.into()))
        );
        assert!(
            exclusion
                .disconnect_session_keeping_provider(&pool)
                .await
                .unwrap()
        );
        assert!(
            rig.writes().is_empty(),
            "recovery issues no physical mutation"
        );
        assert!(rig.core.world().sessions[1].live);
        assert!(!hosted::held());
        drop(exclusion);
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn idle_ended_bound_restart_repairs_without_physical_close_pg() {
    ended(
        HostedState::Bound,
        "idle_ended_bound_restart_repairs_without_physical_close_pg",
    );
}

#[test]
fn a_restart_retires_a_core_session_unasked_only_once_it_ended_pg() {
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    let name = "a_restart_retires_a_core_session_unasked_only_once_it_ended_pg";
    let Some((rig, runtime)) = rig(name, true) else {
        return;
    };
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        runtime.block_on(async {
            let _root = TestRuntimeRootGuard::new();
            let bound = HostedState::Bound;
            let (db, pool, shared, key, _switches) = seeded(&rig, bound).await;
            let core = FakeCore::start(kind);
            let mut record = rig.record_as((&shared.token_hash, &key), bound, "claude");
            let _hosts = core.take_over_stored(&pool, &mut record, &[]).await;
            let state = async || hosted::row(&pool, &key).await.unwrap().0;

            let running = recover(&pool, &shared, &key).await;
            assert!(matches!(running, Ok(None)), "{kind:?}");
            core.reachable(false);
            let unread = recover(&pool, &shared, &key).await;
            let unread = unread.err().expect("an unread end retires nothing");
            assert_eq!(unread.outcome().0, "indeterminate", "{kind:?}: {unread:?}");
            core.reachable(true);
            assert_eq!(state().await, bound, "{kind:?}");

            core.world().sessions[0].live = false;
            let ended = recover(&pool, &shared, &key).await;
            assert!(matches!(ended, Ok(Some(_))), "{kind:?}");
            assert_eq!(state().await, HostedState::Retired, "{kind:?}");
            assert!(rig.writes().is_empty(), "{:?}", rig.writes());
            drop(ended);
            pool.close().await;
            db.drop().await;
        });
    }
}

#[test]
fn unconfirmed_restart_recovery_keeps_row_and_sends_nothing_pg() {
    let Some((rig, runtime)) = rig(
        "unconfirmed_restart_recovery_keeps_row_and_sends_nothing_pg",
        true,
    ) else {
        return;
    };
    runtime.block_on(async {
        let _root = TestRuntimeRootGuard::new();
        let (db, pool, shared, key, _switches) = seeded(&rig, HostedState::Bound).await;
        rig.core.world().down = true;
        assert!(recover(&pool, &shared, &key).await.is_err());
        assert_eq!(
            hosted::row(&pool, &key).await,
            Some((HostedState::Bound, hosted::EXECUTION.into()))
        );
        assert!(rig.writes().is_empty());
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn restart_recovery_rechecks_dispatch_under_fence_pg() {
    let Some((rig, runtime)) = rig("restart_recovery_rechecks_dispatch_under_fence_pg", false)
    else {
        return;
    };
    runtime.block_on(async {
        let _root = TestRuntimeRootGuard::new();
        let (db, pool, shared, key, _switches) = seeded(&rig, HostedState::Bound).await;
        rig.end();
        let (changed_pool, changed_key) = (pool.clone(), key.clone());
        probe_after_fence(Box::new(move || Box::pin(async move {
            let changed = sqlx::query("UPDATE sessions SET active_dispatch_id = 'moved-dispatch' WHERE session_key = $1")
                .bind(changed_key).execute(&changed_pool).await.unwrap();
            assert_eq!(changed.rows_affected(), 1);
        })));
        assert!(recover(&pool, &shared, &key).await.is_err());
        assert_eq!(hosted::row(&pool, &key).await, Some((HostedState::Bound, hosted::EXECUTION.into())));
        assert!(rig.writes().is_empty());
        pool.close().await;
        db.drop().await;
    });
}

#[test]
fn mm_final_current_change_keeps_successor_pg() {
    let Some((rig, runtime)) = rig("mm_final_current_change_keeps_successor_pg", false) else {
        return;
    };
    runtime.block_on(async {
        let _root = TestRuntimeRootGuard::new();
        let (db, pool, shared, key, _switches) = seeded(&rig, HostedState::Bound).await;
        let mut next = rig.record(&shared.token_hash, &key);
        next.execution_nonce = uuid::Uuid::new_v4().simple().to_string();
        next.source_ref.execution_nonce = next.execution_nonce.clone();
        next.expected.as_mut().unwrap().binding_nonce = next.execution_nonce.clone();
        let (db2, key2, successor) = (pool.clone(), key.clone(), next.clone());
        probe_after_fence(Box::new(move || {
            Box::pin(async move {
                let changed =
                    sqlx::query("UPDATE sessions SET hosted_execution=$1 WHERE session_key=$2")
                        .bind(serde_json::to_value(successor).unwrap())
                        .bind(key2)
                        .execute(&db2)
                        .await
                        .unwrap();
                assert_eq!(changed.rows_affected(), 1);
            })
        }));
        assert!(recover(&pool, &shared, &key).await.is_err());
        assert_eq!(
            load(&pool, &key).await.unwrap().record,
            HostedRecord::Known(Box::new(next))
        );
        assert!(hosted::held());
        assert!(rig.writes().is_empty());
        pool.close().await;
        db.drop().await;
    });
}

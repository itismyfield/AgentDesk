use super::*;
use crate::db::intake_outbox::FailedPreAcceptSweepOutcome;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::cluster::execution_requirements::tests::ready_node;
use crate::services::session_forwarding::probe::fixture_tests::ScopedReadinessProbe;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use std::path::Path;
use std::time::Duration;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn isolated_home(root: &Path) -> TestResult<crate::config::TestEnvVarGuard> {
    let home = root.join("home");
    std::fs::create_dir_all(&home)?;
    Ok(
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "HOME",
            &std::fs::canonicalize(home)?,
        ),
    )
}

fn org_profile(root: &Path, profile: &str) -> TestResult {
    let home = std::fs::canonicalize(root.join("home"))?.join(".adk/profiles/claude/work");
    std::fs::create_dir_all(&home)?;
    let path = crate::runtime_layout::org_schema_path(root);
    std::fs::create_dir_all(path.parent().ok_or("org parent")?)?;
    let schema = serde_yaml::to_string(&json!({
        "version":1,
        "agents":{},
        "provider_auth_profiles":{"work":{"provider":"claude","home":home}},
        "provider_auth_primary_profiles":{"claude":profile}
    }))?;
    crate::services::discord::org_schema::parse_org_schema(&schema)?;
    std::fs::write(path, schema)?;
    Ok(())
}

fn modern_node(id: &str) -> Value {
    let mut node = ready_node(id, "linux");
    node["capabilities"]["execution_readiness_version"] = json!(1);
    node["capabilities"]["execution_readiness"]["providers"]["claude"]["credential_profiles"]["work"] =
        json!(false);
    node
}

async fn worker(pool: &PgPool, id: &str, capabilities: Value) -> TestResult {
    sqlx::query(
        "INSERT INTO worker_nodes(instance_id,status,labels,capabilities,last_heartbeat_at)
         VALUES ($1,'online','[]',$2,NOW())",
    )
    .bind(id)
    .bind(capabilities)
    .execute(pool)
    .await?;
    Ok(())
}

async fn failed_source(pool: &PgPool, id: &str, owned: bool) -> TestResult<i64> {
    sqlx::query("INSERT INTO agents(id,name,provider) VALUES ('sweep-boundary','Sweep','claude')")
        .execute(pool)
        .await?;
    let source = sqlx::query_scalar(
        "INSERT INTO intake_outbox(
            target_instance_id,forwarded_by_instance_id,required_labels,
            channel_id,user_msg_id,request_owner_id,user_text,turn_kind,agent_id,
            provider,status,attempt_no,admission_kind,owner_instance_id,owner_generation,
            execution_requirements,attachment_refs,completed_at,updated_at)
         VALUES ($1,'leader','[]','sweep-channel','sweep-message','user','hello','standard',
            'sweep-boundary','claude','failed_pre_accept',1,$2,$3,$4,'{}','[]',NOW(),
            NOW()-INTERVAL '1 hour') RETURNING id",
    )
    .bind(id)
    .bind(if owned { "forwarded" } else { "local" })
    .bind(owned.then_some(id))
    .bind(owned.then_some(3_i64))
    .fetch_one(pool)
    .await?;
    if owned {
        sqlx::query(
            "INSERT INTO intake_session_owners(
                provider,raw_channel_id,owner_instance_id,generation,status)
             VALUES ('claude','sweep-channel',$1,3,'active')",
        )
        .bind(id)
        .execute(pool)
        .await?;
    }
    Ok(source)
}

async fn children(pool: &PgPool, source: i64) -> TestResult<i64> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM intake_outbox WHERE parent_outbox_id=$1")
            .bind(source)
            .fetch_one(pool)
            .await?,
    )
}

async fn waiting_sweep(pool: &PgPool, blocker: i32) -> TestResult<(i32, DateTime<Utc>)> {
    let wait = async {
        loop {
            let found = sqlx::query_as::<_, (i32, DateTime<Utc>)>(
                "SELECT pid,xact_start FROM pg_stat_activity
                 WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid))",
            )
            .bind(blocker)
            .fetch_optional(pool)
            .await?;
            if let Some(found) = found {
                return Ok::<_, sqlx::Error>(found);
            }
            tokio::task::yield_now().await;
        }
    };
    Ok(tokio::time::timeout(Duration::from_secs(10), wait).await??)
}

async fn source_is_locked(pool: &PgPool, source: i64) -> TestResult {
    let mut probe = pool.begin().await?;
    let result = sqlx::query("SELECT id FROM intake_outbox WHERE id=$1 FOR UPDATE NOWAIT")
        .bind(source)
        .fetch_optional(&mut *probe)
        .await;
    assert!(
        matches!(&result, Err(sqlx::Error::Database(error)) if error.code().as_deref()==Some("55P03")),
        "the sweep must retain its source lock while waiting: {result:?}"
    );
    probe.rollback().await?;
    Ok(())
}

async fn hold_worker(pool: &PgPool, id: &str) -> TestResult<(Transaction<'static, Postgres>, i32)> {
    let mut blocker = pool.begin().await?;
    let backend = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await?;
    sqlx::query("UPDATE worker_nodes SET last_heartbeat_at=NOW() WHERE instance_id=$1")
        .bind(id)
        .execute(&mut *blocker)
        .await?;
    Ok((blocker, backend))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pre_accept_sweep_observes_forwarding_expiry_after_worker_lock_wait_pg() -> TestResult {
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let _home = isolated_home(runtime.path())?;
    org_profile(runtime.path(), "default")?;
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let id = format!("sweep-remote-{}", uuid::Uuid::new_v4());
    let origin = "http://127.0.0.1:1";
    let mut node = modern_node(&id);
    node["capabilities"]["agentdesk_api"] = json!({"base_url":origin,"node_probe_v1":true});
    node["api_base_url"] = json!(origin);
    let cache = ScopedReadinessProbe::verified(&id, origin, Utc::now().timestamp_millis() + 60_000);
    assert!(super::super::readiness::evaluate_declared(&node, "claude", Some("default")).eligible);
    worker(&pool, &id, node["capabilities"].clone()).await?;
    let source = failed_source(&pool, &id, false).await?;
    let (blocker, backend) = hold_worker(&pool, &id).await?;
    let sweep_pool = pool.clone();
    let sweep =
        tokio::spawn(async move { sweep_failed_pre_accept_once(&sweep_pool, 5, 60, None).await });
    let observed = waiting_sweep(&pool, backend).await;
    if observed.is_err() {
        blocker.rollback().await?;
        let result = sweep.await?;
        panic!("sweep never waited on worker lock: {result:?}");
    }
    source_is_locked(&pool, source).await?;
    cache.expire();
    assert_eq!(
        crate::services::session_forwarding::probe::readiness_reason(&node).as_deref(),
        Some("forwarding_probe_expired")
    );
    blocker.commit().await?;
    assert_eq!(
        sweep.await??,
        FailedPreAcceptSweepOutcome::NoCapableTarget { source_id: source }
    );
    assert_eq!(children(&pool, source).await?, 0);
    pool.close().await;
    fixture.drop().await;
    Ok(())
}

async fn adopt_on(pool: &PgPool, root: &Path, thread: &str, node: &str) -> TestResult {
    use crate::db::dispatched_sessions::hosted_execution::external::{AdoptRow, adopt_external_pg};
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    let sid = uuid::Uuid::new_v4().to_string();
    let transcript = root.join(format!("{sid}.jsonl"));
    std::fs::write(&transcript, "{}\n")?;
    let mut owner = test_support::owner(thread);
    owner.owner_node = node.into();
    let bound = test_support::record(&owner, &sid, HostedState::Bound);
    let mut record = test_support::externally_owned(&bound, &transcript, &sid);
    record.location.as_mut().ok_or("location")?.execution_node = node.into();
    let row = AdoptRow {
        session_key: "claude/hash/mac-b:adopted",
        agent_id: None,
        cwd: "/work",
        record: &record,
    };
    adopt_external_pg(pool, row, async { Ok(()) }).await??;
    Ok(())
}

async fn stored(pool: &PgPool, id: i64) -> TestResult<IntakeOutboxRow> {
    Ok(sqlx::query_as("SELECT * FROM intake_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adopted_input_runs_on_a_node_without_login_while_ordinary_input_is_refused_pg()
-> TestResult {
    use crate::services::cluster::execution_requirements::validate_worker;
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode, owner_record::snapshot::tests::Fixture,
        pg_tests::ctx_for_channel, routine_execution_target, try_route_intake,
    };
    use crate::services::cluster::readiness::{ScopedExecutionProbe, record_poller_progress};
    const PARENT: &str = "826500";
    const THREAD: &str = "826702";
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let _home = isolated_home(runtime.path())?;
    org_profile(runtime.path(), "default")?;
    let _local = ScopedExecutionProbe::install(&[("claude", false)]);
    record_poller_progress("claude");
    let origin = "http://127.0.0.1:1";
    let _forwarding =
        ScopedReadinessProbe::verified("mac-b", origin, Utc::now().timestamp_millis() + 60_000);
    let f = Fixture::new(PARENT).await;
    let pool = &f.pool;
    sqlx::query("UPDATE agents SET execution_requirements=$1")
        .bind(json!({"os":["macos", std::env::consts::OS]}))
        .execute(pool)
        .await?;
    sqlx::query("UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,'{execution_readiness,providers,claude,credential_profiles,default}','false') || $1 WHERE instance_id='mac-b'")
        .bind(json!({"execution_readiness_version":1,"agentdesk_api":{"base_url":origin,"node_probe_v1":true}}))
        .execute(pool)
        .await?;
    adopt_on(pool, runtime.path(), THREAD, "mac-b").await?;

    let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, THREAD);
    ctx.leader_instance_id = "mac-a";
    ctx.policy_channel_id = PARENT;
    let source = match try_route_intake(pool, &ctx).await {
        IntakeRouterDecision::Forwarded {
            target_instance_id,
            outbox_id,
            ..
        } if target_instance_id == "mac-b" => outbox_id,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        routine_execution_target(pool, "claude", THREAD, "mac-a", false).await?,
        Some("mac-b".into())
    );
    let adopted = stored(pool, source).await?;
    assert_eq!(validate_worker(&adopted), Ok(()));
    let mut ordinary = stored(pool, source).await?;
    ordinary.routing_plan = None;
    assert_eq!(
        validate_worker(&ordinary),
        Err("provider_credentials_missing".into())
    );

    sqlx::query("UPDATE intake_outbox SET status='failed_pre_accept',completed_at=NOW(),routing_plan=NULL WHERE id=$1")
        .bind(source)
        .execute(pool)
        .await?;
    assert_eq!(
        sweep_failed_pre_accept_once(pool, 5, 60, None).await?,
        FailedPreAcceptSweepOutcome::NoCapableTarget { source_id: source }
    );
    sqlx::query("UPDATE intake_outbox SET routing_plan=$2 WHERE id=$1")
        .bind(source)
        .bind(&adopted.routing_plan)
        .execute(pool)
        .await?;
    let retried = match sweep_failed_pre_accept_once(pool, 5, 60, None).await? {
        FailedPreAcceptSweepOutcome::Retried { new_id, .. } => new_id,
        other => panic!("{other:?}"),
    };
    assert_eq!(validate_worker(&stored(pool, retried).await?), Ok(()));
    f.finish().await;
    Ok(())
}

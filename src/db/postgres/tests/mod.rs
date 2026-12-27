use super::{
    AdvisoryLockLease, POSTGRES_MIGRATOR, close_test_pool, connect_test_pool_and_migrate_config,
    connect_test_pool_with_max_connections_and_migrate, create_test_database, health_check,
    with_startup_advisory_lock,
};
use crate::services::settings::startup::{startup_reseed, sync_agents_from_config_pg};
use crate::test_support::wait::{WAIT_CAP, await_within, join_within, poll_within};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Executor as _, PgConnection, PgPool, Row};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::sync::{Mutex, Notify};

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        return message.clone();
    }
    if let Some(message) = payload.downcast_ref::<&str>() {
        return (*message).to_string();
    }
    "non-string panic payload".to_string()
}

pub(super) struct TestDatabase {
    admin_url: String,
    database_name: String,
    database_url: String,
    base_options: PgConnectOptions,
    base_password: Option<String>,
    cleanup_armed: bool,
}

impl TestDatabase {
    pub(super) async fn create() -> Self {
        let base = super::postgres_test_database_url_base().unwrap_or_else(|| {
            panic!(
                "db::postgres Config fixtures require POSTGRES_TEST_DATABASE_URL_BASE before CREATE"
            )
        });
        let (parsed_base, base_password, base_url) =
            crate::db::fixture_target::parse_fixture_url_parts(
                &base,
                "db::postgres configured fixture base",
            )
            .unwrap_or_else(|error| {
                panic!("db::postgres fixture base is invalid before CREATE: {error}")
            });
        crate::db::fixture_target::config_base_is_representable(&parsed_base).unwrap_or_else(
            |error| {
                panic!(
                    "db::postgres Config fixtures cannot represent the configured base before CREATE: {error}"
                )
            },
        );
        let admin_db = std::env::var("POSTGRES_TEST_ADMIN_DB")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "postgres".to_string());
        let database_name = format!("agentdesk_pg_{}", uuid::Uuid::new_v4().simple());
        let database_url_for = |database: &str| {
            let mut url = base_url.clone();
            url.set_path(&format!("/{database}"));
            url.to_string()
        };
        let admin_url = database_url_for(&admin_db);
        let database_url = database_url_for(&database_name);
        create_test_database(&admin_url, &database_name, "db::postgres tests")
            .await
            .expect("create postgres test db");

        Self {
            admin_url,
            database_name,
            database_url,
            base_options: parsed_base.options,
            base_password,
            cleanup_armed: true,
        }
    }

    pub(super) async fn drop(mut self) {
        let result =
            super::drop_test_database(&self.admin_url, &self.database_name, "db::postgres tests")
                .await;
        if result.is_ok() {
            self.cleanup_armed = false;
        }
        result.expect("drop postgres test db");
    }
}

impl Drop for TestDatabase {
    fn drop(&mut self) {
        if !self.cleanup_armed {
            return;
        }
        let result =
            cleanup_test_database_from_drop(self.admin_url.clone(), self.database_name.clone());
        if let Err(error) = result {
            if std::thread::panicking() {
                eprintln!("LEAKED-TEST-DATABASE {}: {error}", self.database_name);
            } else {
                panic!(
                    "postgres test database {} leaked: {error}",
                    self.database_name
                );
            }
        }
    }
}

fn cleanup_test_database_from_drop(admin_url: String, database_name: String) -> Result<(), String> {
    let worker_name = format!("db fixture cleanup {database_name}");
    let handle = std::thread::Builder::new()
        .name(worker_name)
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|error| format!("cleanup runtime build failed: {error}"))?;
            runtime.block_on(super::drop_test_database(
                &admin_url,
                &database_name,
                "db::postgres tests Drop",
            ))
        })
        .map_err(|error| format!("cleanup worker spawn failed: {error}"))?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        join_within(handle, Duration::from_secs(120))
    }))
    .map_err(|payload| format!("cleanup worker failed: {}", panic_message(payload)))?;
    result.map_err(|error| format!("async cleanup failed: {error}"))
}

async fn migrate_through_version(pool: &PgPool, max_version: i64) -> Result<(), String> {
    use sqlx::migrate::Migrator;
    use std::borrow::Cow;

    let migrator = Migrator {
        migrations: Cow::Owned(
            POSTGRES_MIGRATOR
                .iter()
                .filter(|migration| migration.version <= max_version)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    migrator
        .run(pool)
        .await
        .map_err(|error| format!("run postgres migrations through {max_version}: {error}"))
}

async fn apply_deploy_gate_constraint<'a>(
    pool: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
) -> Result<(), String> {
    let migration = POSTGRES_MIGRATOR
        .iter()
        .find(|migration| migration.version == 100)
        .expect("deploy-gate constraint migration"); // agentdesk-audit: allow-unwrap — embedded migration 0100 is required by this test
    pool.execute(sqlx::AssertSqlSafe(migration.sql.as_ref()))
        .await
        .map(|_| ())
        .map_err(|error| format!("apply deploy-gate constraint migration: {error}"))
}

async fn commit_blocking_writer(pool: &PgPool, writer: &mut PgConnection) {
    let mut migration = pool.acquire().await.expect("migration connection").detach();
    let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *writer)
        .await
        .expect("writer PID");
    let migration_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut migration)
        .await
        .expect("migration PID");
    let context = format!("auto_queue_entries lock migration={migration_pid} writer={writer_pid}");
    let waiting = poll_within(
        async || {
            let (locks, blockers): (Vec<String>, Vec<i32>) = sqlx::query_as(
                "SELECT ARRAY(SELECT mode FROM pg_locks
                WHERE pid=$1 AND locktype='relation' AND NOT granted
                  AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
                  AND relation='auto_queue_entries'::regclass),
                pg_blocking_pids($1)",
            )
            .bind(migration_pid)
            .fetch_one(pool)
            .await
            .map_err(|error| error.to_string())?;
            if !locks.is_empty() && blockers.contains(&writer_pid) {
                Ok(())
            } else {
                Err(format!("waiting locks={locks:?} blockers={blockers:?}"))
            }
        },
        WAIT_CAP,
        &context,
    );
    let migration_result = apply_deploy_gate_constraint(&mut migration);
    tokio::pin!(migration_result);
    tokio::select! {
        result = &mut migration_result => panic!("{context} completed before writer commit: {result:?}"),
        observed = waiting => observed.expect("migration must wait for writer"),
    }
    await_within(sqlx::query("COMMIT").execute(writer), WAIT_CAP)
        .await
        .expect("commit safe legacy writer");
    await_within(migration_result, WAIT_CAP)
        .await
        .expect("apply constraint after writer commit");
}

async fn seed_auto_queue_run(pool: &PgPool, run_id: &str) {
    sqlx::query("INSERT INTO auto_queue_runs (id, status) VALUES ($1, 'generated')")
        .bind(run_id)
        .execute(pool)
        .await
        .expect("seed auto-queue run"); // agentdesk-audit: allow-unwrap — test-only PostgreSQL fixture
}

async fn insert_phase_gate_kind(
    pool: &PgPool,
    entry_id: &str,
    run_id: &str,
    phase_gate_kind: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO auto_queue_entries (id, run_id, status, phase_gate_kind)
             VALUES ($1, $2, 'pending', $3)",
    )
    .bind(entry_id)
    .bind(run_id)
    .bind(phase_gate_kind)
    .execute(pool)
    .await
    .map(|_| ())
}
pub(super) fn postgres_test_config(test_db: &TestDatabase) -> crate::config::Config {
    let mut config = crate::config::Config::default();
    config.database.enabled = true;
    config.database.pool_max = 4;
    config.database.host = test_db.base_options.get_host().to_string();
    config.database.port = test_db.base_options.get_port();
    config.database.dbname = test_db.database_name.clone();
    config.database.user = test_db.base_options.get_username().to_string();
    config.database.password = test_db.base_password.clone();
    config.github.repos = vec!["itismyfield/AgentDesk".to_string()];
    config.agents = vec![crate::config::AgentDef {
        id: "pg-agent".to_string(),
        kind: None,
        name: "PG Agent".to_string(),
        name_ko: Some("피지 에이전트".to_string()),
        provider: "codex".to_string(),
        claude: Default::default(),
        channels: crate::config::AgentChannels::new().with(
            "codex",
            crate::config::AgentChannelConfig::from("pg-agent-cdx"),
        ),
        peer_keywords: Vec::new(),
        peer_directory: true,
        link_previews: false,
        avatar_emoji: Some(":gear:".to_string()),
        preferred_intake_node_labels: None,
        o_home: None,
        memory_group: None,
    }];
    config
}

#[test]
fn ownership_registry_key_matches_between_admin_url_and_config_options() {
    let admin_url = "postgresql://fixture@db.example:15432/postgres";
    let admin_options = super::parse_test_postgres_options(admin_url, "registry-key admin")
        .expect("parse registry-key admin URL");
    let database_name = "agentdesk_pg_key";
    let mut config = crate::config::Config::default();
    config.database.host = admin_options.get_host().to_string();
    config.database.port = admin_options.get_port();
    config.database.dbname = database_name.to_string();
    let database_options = super::test_database_config_options(&config);

    assert_eq!(
        super::test_database_registry_key(&admin_options, database_name),
        super::test_database_registry_key(&database_options, database_name)
    );
}

#[test]
fn checksum_resolution_filters_down_migrations_to_avoid_false_positive() {
    use sqlx::migrate::MigrationType;

    let mut reversible_versions: Vec<i64> = POSTGRES_MIGRATOR
        .iter()
        .filter(|m| matches!(m.migration_type, MigrationType::ReversibleUp))
        .map(|m| m.version)
        .collect();
    reversible_versions.sort();
    reversible_versions.dedup();

    assert!(
        !reversible_versions.is_empty(),
        "test guards a real bug only when the tree contains at least one reversible migration; \
             if all migrations became `Simple` the filter is no longer load-bearing — adjust this test"
    );

    let filtered: BTreeMap<i64, &[u8]> = POSTGRES_MIGRATOR
        .iter()
        .filter(|migration| !migration.migration_type.is_down_migration())
        .map(|migration| (migration.version, migration.checksum.as_ref()))
        .collect();

    for version in reversible_versions {
        let up_checksum = POSTGRES_MIGRATOR
            .iter()
            .find(|m| {
                m.version == version && matches!(m.migration_type, MigrationType::ReversibleUp)
            })
            .map(|m| m.checksum.as_ref())
            .expect("reversible up entry");
        let down_checksum = POSTGRES_MIGRATOR
            .iter()
            .find(|m| {
                m.version == version && matches!(m.migration_type, MigrationType::ReversibleDown)
            })
            .map(|m| m.checksum.as_ref())
            .expect("reversible down entry");
        assert_ne!(
            up_checksum, down_checksum,
            "test only catches the bug when up/down checksums actually differ"
        );

        let resolved = filtered
            .get(&version)
            .copied()
            .expect("filtered map must retain reversible up version");
        assert_eq!(
            resolved, up_checksum,
            "filtered checksum map for version {version} must keep Up, not Down"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exhausted_notice_migration_asks_only_for_recent_failures_pg() {
    let test_db = TestDatabase::create().await;
    let pool = super::connect_test_pool_with_max_connections(
        &test_db.database_url,
        "exhausted notice migration",
        4,
    )
    .await
    .expect("connect exhausted notice migration database");
    migrate_through_version(&pool, 20_261_225_069_999)
        .await
        .expect("migrate to the release before the notice column");
    sqlx::query(
        "INSERT INTO intake_outbox (target_instance_id, forwarded_by_instance_id, channel_id,
            user_msg_id, request_owner_id, user_text, turn_kind, agent_id, provider,
            status, completed_at)
         SELECT 'worker', 'leader', message, message, '1', 'hello', 'normal', 'agent', 'claude',
                'failed_pre_accept', NOW() - age
           FROM (VALUES ('7651021', INTERVAL '30 days'), ('7651022', INTERVAL '10 minutes'))
                AS failed(message, age)",
    )
    .execute(&pool)
    .await
    .expect("seed failures recorded before the migration");
    migrate_through_version(&pool, i64::MAX)
        .await
        .expect("apply the notice migration");

    while crate::db::intake_outbox::notify_exhausted_once(&pool, Some((5, 300)))
        .await
        .expect("notify exhausted forwards")
        .is_some()
    {}
    let targets: Vec<String> = sqlx::query_scalar("SELECT target FROM message_outbox")
        .fetch_all(&pool)
        .await
        .expect("read notices");
    assert_eq!(targets, ["channel:7651022"]);
    assert!(
        !crate::db::intake_outbox::exhausted_notice_sent(&pool, "claude", 7_651_021, 7_651_021)
            .await
            .expect("read the older failure"),
        "an input nobody was asked to resend stays queued"
    );

    pool.close().await;
    test_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deploy_gate_constraint_serializes_concurrent_legacy_writer() {
    let test_db = TestDatabase::create().await;
    let pool = super::connect_test_pool_with_max_connections(
        &test_db.database_url,
        "deploy-gate concurrent migration",
        6,
    )
    .await
    .expect("connect concurrent migration database");
    migrate_through_version(&pool, 99)
        .await
        .expect("migrate concurrent database through 99");
    seed_auto_queue_run(&pool, "run-concurrent").await;

    let mut writer = pool
        .acquire()
        .await
        .expect("acquire legacy writer")
        .detach();
    sqlx::query("BEGIN")
        .execute(&mut writer)
        .await
        .expect("begin legacy writer");
    insert_phase_gate_kind(
        &pool,
        "entry-safe-before-lock",
        "run-concurrent",
        Some("pr-confirm"),
    )
    .await
    .expect("seed safe row before migration");
    sqlx::query(
        "INSERT INTO auto_queue_entries (id, run_id, status, phase_gate_kind)
             VALUES ('entry-legacy-writer', 'run-concurrent', 'pending', 'pr-confirm')",
    )
    .execute(&mut writer)
    .await
    .expect("seed uncommitted legacy writer row");

    commit_blocking_writer(&pool, &mut writer).await;

    let error = sqlx::query(
        "INSERT INTO auto_queue_entries (id, run_id, status, phase_gate_kind)
             VALUES ('entry-after-constraint', 'run-concurrent', 'pending', 'deploy-gate')",
    )
    .execute(&mut writer)
    .await
    .expect_err("legacy writer cannot commit deploy-gate after constraint");
    assert_eq!(
        error
            .as_database_error()
            .and_then(|error| error.constraint()),
        Some("auto_queue_entries_deploy_gate_unavailable_check")
    );

    drop(writer);
    pool.close().await;
    test_db.drop().await;
}

#[tokio::test]
async fn postgres_migrations_and_startup_reseed_prepare_empty_database() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);

    let pool = connect_test_pool_and_migrate_config(&config, "db::postgres migration test pool")
        .await
        .expect("connect and migrate postgres")
        .expect("postgres pool");
    startup_reseed(&pool, &config)
        .await
        .expect("startup reseed postgres");

    let migration_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .expect("count sqlx migrations");
    assert!(migration_count >= 1);

    let server_port: String = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
        .bind("server_port")
        .fetch_one(&pool)
        .await
        .expect("server_port in kv_meta");
    assert_eq!(server_port, config.server.port.to_string());

    let runtime_config_raw: String = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
        .bind("runtime-config")
        .fetch_one(&pool)
        .await
        .expect("runtime-config in kv_meta");
    let runtime_config: serde_json::Value =
        serde_json::from_str(&runtime_config_raw).expect("parse runtime-config json");
    assert_eq!(
        runtime_config
            .get("rateLimitWarningPct")
            .and_then(|value| value.as_u64()),
        Some(80)
    );

    let repo_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM github_repos WHERE id = $1")
        .bind("itismyfield/AgentDesk")
        .fetch_one(&pool)
        .await
        .expect("count github_repos");
    assert_eq!(repo_count, 1);

    let pipeline_stage_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pipeline_stages")
        .fetch_one(&pool)
        .await
        .expect("count pipeline_stages");
    assert_eq!(
        pipeline_stage_count, 0,
        "pipeline stages are user-configured; startup must not seed card states into them"
    );

    let agent_row = sqlx::query(
        "SELECT id, provider, discord_channel_cdx
             FROM agents
             WHERE id = $1",
    )
    .bind("pg-agent")
    .fetch_one(&pool)
    .await
    .expect("load seeded postgres agent");
    assert_eq!(agent_row.get::<String, _>("provider"), "codex");
    assert_eq!(
        agent_row.get::<Option<String>, _>("discord_channel_cdx"),
        Some("pg-agent-cdx".to_string())
    );

    close_test_pool(pool, "db::postgres migration test pool")
        .await
        .expect("close postgres pool");
    assert!(test_db.database_url.contains("agentdesk_pg_"));
    test_db.drop().await;
}

async fn shared_configuration_snapshot(pool: &PgPool) -> BTreeMap<String, serde_json::Value> {
    let mut snapshot = BTreeMap::new();
    for table in ["kv_meta", "agents", "github_repos", "pipeline_stages"] {
        let sql = format!(
            "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]'::jsonb) FROM {table} t"
        );
        let rows = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_one(pool)
            .await
            .expect("snapshot shared configuration");
        snapshot.insert(table.to_string(), rows);
    }
    snapshot
}

const RETIRED_ESCALATION_KEY: &str = concat!("escalation-settings", "-override");

#[tokio::test]
async fn postgres_worker_reseed_preserves_all_leader_configuration_and_overrides() {
    let test_db = TestDatabase::create().await;
    let mut leader = postgres_test_config(&test_db);
    leader.cluster.enabled = true;
    leader.cluster.role = crate::config::ClusterRole::Hub;
    let pool = connect_test_pool_and_migrate_config(&leader, "shared config ownership")
        .await
        .expect("migrate")
        .expect("pool");
    startup_reseed(&pool, &leader).await.expect("seed leader");
    for (key, value) in [
        ("runtime-config", r#"{"rateLimitWarningPct":88}"#),
        (RETIRED_ESCALATION_KEY, r#"{"mode":"pm"}"#),
        ("workspace_root", "/leader/workspaces"),
    ] {
        super::shared_config::upsert_kv_meta(&pool, key, value)
            .await
            .expect("live override");
    }
    let before = shared_configuration_snapshot(&pool).await;
    let mut worker = leader.clone();
    worker.server.port = 12345;
    worker.github.repos = vec!["worker/local-only".to_string()];
    worker.agents[0].id = "worker-local".into();
    worker.runtime.rate_limit_warning_pct = Some(87);
    worker.runtime.reset_overrides_on_restart = true;
    for role in ["runner", "worker", "auto"] {
        worker.cluster.role = role.parse().unwrap();
        with_startup_advisory_lock(&pool, || startup_reseed(&pool, &worker))
            .await
            .expect("read shared configuration");
        assert_eq!(
            shared_configuration_snapshot(&pool).await,
            before,
            "role={role}"
        );
    }

    startup_reseed(&pool, &leader).await.expect("leader reseed");
    let retired: i64 = sqlx::query_scalar("SELECT count(*) FROM kv_meta WHERE key = $1")
        .bind(RETIRED_ESCALATION_KEY)
        .fetch_one(&pool)
        .await
        .expect("retired row count");
    assert_eq!(retired, 0);

    leader.runtime.reset_overrides_on_restart = true;
    leader.runtime.rate_limit_warning_pct = Some(85);
    startup_reseed(&pool, &leader).await.expect("leader reset");
    let raw: String = sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = 'runtime-config'")
        .fetch_one(&pool)
        .await
        .expect("runtime config");
    let runtime: serde_json::Value = serde_json::from_str(&raw).expect("runtime JSON");
    assert_eq!(runtime["rateLimitWarningPct"], 85);
    close_test_pool(pool, "shared config ownership")
        .await
        .expect("close");
    test_db.drop().await;
}

#[tokio::test]
async fn postgres_worker_first_boot_requires_leader_without_seeding_shared_config() {
    let test_db = TestDatabase::create().await;
    let mut config = postgres_test_config(&test_db);
    config.cluster.enabled = true;
    config.cluster.role = crate::config::ClusterRole::Runner;
    let pool = connect_test_pool_and_migrate_config(&config, "worker first boot")
        .await
        .expect("schema migrations still run")
        .expect("pool");
    let before = shared_configuration_snapshot(&pool).await;
    let error = startup_reseed(&pool, &config)
        .await
        .expect_err("leader is absent");
    assert!(error.contains("cluster.role=hub"), "{error}");
    assert_eq!(shared_configuration_snapshot(&pool).await, before);

    let mut leader = config.clone();
    leader.cluster.role = crate::config::ClusterRole::Hub;
    let (leader_result, worker_result) = tokio::join!(
        with_startup_advisory_lock(&pool, || startup_reseed(&pool, &leader)),
        with_startup_advisory_lock(&pool, || startup_reseed(&pool, &config)),
    );
    leader_result.expect("leader initializes shared configuration");
    if let Err(error) = worker_result {
        assert!(error.contains("cluster.role=hub"), "{error}");
    }
    startup_reseed(&pool, &config)
        .await
        .expect("worker retry after leader boot");
    close_test_pool(pool, "worker first boot")
        .await
        .expect("close");
    test_db.drop().await;
}

#[tokio::test]
async fn sync_agents_writes_and_preserves_preferred_intake_node_labels() {
    let test_db = TestDatabase::create().await;
    let mut config = postgres_test_config(&test_db);

    let pool =
        connect_test_pool_and_migrate_config(&config, "db::postgres intake-label sync test pool")
            .await
            .expect("connect and migrate postgres")
            .expect("postgres pool");

    let read_labels = |id: &'static str| {
        let pool = pool.clone();
        async move {
            let value: serde_json::Value =
                sqlx::query_scalar("SELECT preferred_intake_node_labels FROM agents WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("read preferred_intake_node_labels");
            value
        }
    };

    config.agents[0].preferred_intake_node_labels = Some(vec!["mac-mini".to_string()]);
    sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .expect("sync with labels");
    assert_eq!(
        read_labels("pg-agent").await,
        serde_json::json!(["mac-mini"])
    );

    sqlx::query("UPDATE agents SET preferred_intake_node_labels = $1 WHERE id = $2")
        .bind(serde_json::json!(["mac-book"]))
        .bind("pg-agent")
        .execute(&pool)
        .await
        .expect("seed out-of-band label");
    config.agents[0].preferred_intake_node_labels = None;
    sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .expect("sync with absent field");
    assert_eq!(
        read_labels("pg-agent").await,
        serde_json::json!(["mac-book"]),
        "absent field (None) must not wipe an out-of-band label"
    );

    config.agents[0].preferred_intake_node_labels =
        Some(vec!["mac-mini".to_string(), "release".to_string()]);
    sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .expect("sync overwrite labels");
    assert_eq!(
        read_labels("pg-agent").await,
        serde_json::json!(["mac-mini", "release"])
    );

    config.agents[0].preferred_intake_node_labels = Some(Vec::new());
    sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .expect("sync explicit clear");
    assert_eq!(
        read_labels("pg-agent").await,
        serde_json::json!([]),
        "Some([]) must explicitly clear the label"
    );

    close_test_pool(pool, "db::postgres intake-label sync test pool")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
}

#[tokio::test]
async fn core_status_constraints_reject_invalid_values_and_allow_valid_states() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);

    let pool = connect_test_pool_and_migrate_config(&config, "db::postgres status check test pool")
        .await
        .expect("connect and migrate postgres")
        .expect("postgres pool");

    let agent_error = sqlx::query(
        "INSERT INTO agents (id, name, provider, status)
             VALUES ('agent-bad-status', 'Bad Status', 'claude', 'busy-now')",
    )
    .execute(&pool)
    .await
    .expect_err("unknown agents.status must be rejected");
    assert!(
        agent_error
            .to_string()
            .contains("agents_status_known_check"),
        "expected agents.status CHECK violation, got: {agent_error}"
    );

    sqlx::query(
        "INSERT INTO agents (id, name, provider, status)
             VALUES ('agent-valid-status', 'Valid Status', 'claude', 'working')",
    )
    .execute(&pool)
    .await
    .expect("valid agents.status should insert");

    let kanban_error = sqlx::query(
        "INSERT INTO kanban_cards (id, title, status)
             VALUES ('card-bad-status', 'Bad Status', 'in progress')",
    )
    .execute(&pool)
    .await
    .expect_err("non-slug kanban_cards.status must be rejected");
    assert!(
        kanban_error
            .to_string()
            .contains("kanban_cards_status_slug_check"),
        "expected kanban status CHECK violation, got: {kanban_error}"
    );

    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status)
             VALUES ('card-valid-status', 'Valid Status', 'qa_test')",
    )
    .execute(&pool)
    .await
    .expect("valid custom kanban slug should insert");

    close_test_pool(pool, "db::postgres status check test pool")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
}

#[tokio::test]
async fn production_literal_sql_prepares_against_migrated_schema_pg() {
    use serde::Deserialize;
    use sqlx::{AssertSqlSafe, SqlSafeStr};

    const PREPARE_ROOTS: [&str; 4] = [
        "src/db/",
        "src/services/routines/",
        "src/services/tui_o/",
        "src/server/",
    ];

    #[derive(Deserialize)]
    struct Inventory {
        counts: Counts,
        rows: Vec<Site>,
    }

    #[derive(Debug, Default, PartialEq, Eq, Deserialize)]
    struct Counts {
        candidates: usize,
        literal: usize,
        composed: usize,
        nonliteral: usize,
        unsupported_kind: usize,
        error: usize,
    }

    #[derive(Deserialize)]
    struct Site {
        path: String,
        line: usize,
        #[serde(flatten)]
        candidate: Candidate,
    }

    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum Candidate {
        Literal { sql: String },
        Composed { sqls: Vec<String> },
        Nonliteral { reason: String },
        UnsupportedKind,
        Error { reason: String },
    }

    let cwd = std::env::current_dir().expect("locate checkout for SQL inventory");
    let root = cwd
        .ancestors()
        .find(|path| path.join("scripts/rust_sql_inventory.py").is_file())
        .expect("locate scripts/rust_sql_inventory.py in the current checkout");
    let mut command = tokio::process::Command::new("python3");
    command
        .current_dir(root)
        .arg("scripts/rust_sql_inventory.py")
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(180), command.output())
        .await
        .expect("production SQL inventory timed out")
        .expect("run production SQL inventory");
    let inventory: Inventory = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid SQL inventory: {error}; {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });

    let mut counts = Counts {
        candidates: inventory.rows.len(),
        ..Default::default()
    };
    let mut covered = [0; PREPARE_ROOTS.len()];
    let mut statements = Vec::new();
    let mut unclassified = Vec::new();
    for Site {
        path,
        line,
        candidate,
    } in inventory.rows
    {
        let sqls = match candidate {
            Candidate::Literal { sql } => {
                counts.literal += 1;
                vec![sql]
            }
            Candidate::Composed { sqls } => {
                counts.composed += 1;
                sqls
            }
            Candidate::Nonliteral { reason } => {
                counts.nonliteral += 1;
                unclassified.push(format!("{path}:{line}: {reason}"));
                continue;
            }
            Candidate::UnsupportedKind => {
                counts.unsupported_kind += 1;
                continue;
            }
            Candidate::Error { reason } => panic!("SQL inventory {path}:{line}: {reason}"),
        };
        if let Some(root) = PREPARE_ROOTS
            .iter()
            .position(|root| path.starts_with(*root))
        {
            covered[root] += 1;
        }
        statements.extend(sqls.into_iter().map(|sql| (path.clone(), line, sql)));
    }
    assert!(output.status.success(), "production SQL inventory failed");
    assert_eq!(inventory.counts.error, 0);
    assert_eq!(counts, inventory.counts);
    assert!(
        unclassified.is_empty(),
        "production SQL without a known shape:\n{}",
        unclassified.join("\n"),
    );
    for (root, count) in PREPARE_ROOTS.into_iter().zip(covered) {
        assert!(count > 0, "no production SQL inventoried in {root}");
    }

    let fixture = TestDatabase::create().await;
    let pool = connect_test_pool_with_max_connections_and_migrate(
        &fixture.database_url,
        "production SQL PREPARE",
        1,
    )
    .await
    .expect("migrate SQL PREPARE fixture");
    let mut conn = pool.acquire().await.expect("get SQL PREPARE connection");
    let checked = statements.len();
    let mut failures = Vec::new();
    for (path, line, sql) in statements {
        if let Err(error) = (&mut *conn)
            .prepare(AssertSqlSafe(sql).into_sql_str())
            .await
        {
            failures.push(format!("{path}:{line}: {error}"));
        }
    }
    drop(conn);
    close_test_pool(pool, "production SQL PREPARE")
        .await
        .expect("close SQL PREPARE fixture pool");
    fixture.drop().await;
    assert!(
        failures.is_empty(),
        "{} of {checked} production statements failed PostgreSQL PREPARE:\n{}",
        failures.len(),
        failures.join("\n"),
    );
}

#[tokio::test]
async fn postgres_json_extract_0058_up_and_down_preserve_array_path_behavior() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);

    let pool = connect_test_pool_and_migrate_config(&config, "db::postgres json_extract test pool")
        .await
        .expect("connect and migrate postgres")
        .expect("postgres pool");

    let (array_value, strict_mismatch, malformed_path, volatility): (
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    ) = sqlx::query_as(
        "SELECT
                json_extract('{\"items\":[{\"id\":\"first\"}]}'::jsonb, '$.items[0].id'),
                json_extract('{\"phase_gate\":[{\"run_id\":\"run-array\"}]}'::jsonb, '$.phase_gate.run_id'),
                json_extract('{}'::jsonb, '$['),
                (SELECT provolatile::text
                 FROM pg_proc
                 WHERE oid = 'json_extract(jsonb,text)'::regprocedure)",
    )
    .fetch_one(&pool)
    .await
    .expect("query 0058 json_extract up behavior");
    assert_eq!(array_value.as_deref(), Some("first"));
    assert_eq!(strict_mismatch, None);
    assert_eq!(malformed_path, None);
    assert_eq!(volatility, "s");

    POSTGRES_MIGRATOR
        .undo(&pool, 57)
        .await
        .expect("undo 0058 json_extract migration");

    let (
        down_literal_value,
        down_array_value,
        down_lax_value,
        down_malformed_path,
        down_volatility,
    ): (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    ) = sqlx::query_as(
        "SELECT
                json_extract('{\"phase_gate\":{\"run_id\":\"run-object\"}}'::jsonb, '$.phase_gate.run_id'),
                json_extract('{\"items\":[{\"id\":\"first\"}]}'::jsonb, '$.items[0].id'),
                json_extract('{\"phase_gate\":[{\"run_id\":\"run-array\"}]}'::jsonb, '$.phase_gate.run_id'),
                json_extract('{}'::jsonb, '$['),
                (SELECT provolatile::text
                 FROM pg_proc
                 WHERE oid = 'json_extract(jsonb,text)'::regprocedure)",
    )
    .fetch_one(&pool)
    .await
    .expect("query 0058 json_extract down behavior");
    assert_eq!(down_literal_value.as_deref(), Some("run-object"));
    assert_eq!(down_array_value, None);
    assert_eq!(down_lax_value, None);
    assert_eq!(down_malformed_path, None);
    assert_eq!(down_volatility, "i");

    close_test_pool(pool, "db::postgres json_extract test pool")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
}

#[tokio::test]
async fn postgres_json_extract_0058_propagates_statement_timeout_not_silent_null() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);

    let pool =
        connect_test_pool_and_migrate_config(&config, "db::postgres json_extract timeout pool")
            .await
            .expect("connect and migrate postgres")
            .expect("postgres pool");

    let mut conn = pool.acquire().await.expect("acquire pg connection");
    sqlx::query("BEGIN")
        .execute(&mut *conn)
        .await
        .expect("begin");
    sqlx::query("SET LOCAL statement_timeout = '5ms'")
        .execute(&mut *conn)
        .await
        .expect("set short statement_timeout");

    let result: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT json_extract(
                ('{\"x\":' || (SELECT pg_sleep(0.5)::text) || '}')::jsonb,
                '$.x'
            )",
    )
    .fetch_one(&mut *conn)
    .await;

    let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;

    match result {
        Err(sqlx::Error::Database(db_err)) if db_err.code().as_deref() == Some("57014") => {}
        Err(sqlx::Error::Database(db_err)) => {
            panic!(
                "expected statement_timeout (SQLSTATE 57014) to surface; got {:?} (code={:?})",
                db_err.message(),
                db_err.code()
            );
        }
        Err(other) => {
            panic!("expected DatabaseError; got {other:?}");
        }
        Ok(value) => {
            panic!(
                "json_extract silently swallowed statement_timeout — got Ok({value:?}) instead of query_canceled. \
                     Regression of #2224 fix: WHEN OTHERS catch-all reintroduced."
            );
        }
    }

    drop(conn);
    close_test_pool(pool, "db::postgres json_extract timeout pool")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
}
#[tokio::test]
async fn postgres_startup_reseed_clears_session_fk_for_removed_agent() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);

    let pool = connect_test_pool_and_migrate_config(
        &config,
        "db::postgres stale agent session fk test pool",
    )
    .await
    .expect("connect and migrate postgres")
    .expect("postgres pool");

    sqlx::query(
        "INSERT INTO agents (
                id, name, provider, status, sprite_number, description, system_prompt, pipeline_config
             ) VALUES ($1, 'Stale E2E', 'codex', 'idle', 1, '', '', '{}')",
    )
    .bind("adk-dashboard-e2e")
    .execute(&pool)
    .await
    .expect("insert stale agent");

    sqlx::query("INSERT INTO sessions (session_key, agent_id, status) VALUES ($1, $2, $3)")
        .bind("stale-sess-1")
        .bind("adk-dashboard-e2e")
        .bind("disconnected")
        .execute(&pool)
        .await
        .expect("insert session referencing stale agent");

    startup_reseed(&pool, &config)
        .await
        .expect("startup reseed must succeed even when sessions reference the removed agent");

    let stale_agent_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE id = $1")
        .bind("adk-dashboard-e2e")
        .fetch_one(&pool)
        .await
        .expect("count stale agents");
    assert_eq!(
        stale_agent_count, 0,
        "stale agent must be deleted by reseed"
    );

    let session_agent: Option<String> =
        sqlx::query_scalar("SELECT agent_id FROM sessions WHERE session_key = $1")
            .bind("stale-sess-1")
            .fetch_one(&pool)
            .await
            .expect("load session agent after reseed");
    assert!(
        session_agent.is_none(),
        "sessions.agent_id must be nulled when the referenced agent is removed"
    );

    close_test_pool(pool, "db::postgres stale agent session fk test pool")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
}

async fn insert_stale_agent_for_sync(pool: &PgPool, id: &str) {
    sqlx::query(
        "INSERT INTO agents (
                id, name, provider, status, sprite_number, description, system_prompt, pipeline_config
             ) VALUES ($1, $1, 'codex', 'idle', 1, '', '', '{}')",
    )
    .bind(id)
    .execute(pool)
    .await
    .expect("insert stale agent");
}

async fn agent_ids_after_sync(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar("SELECT id FROM agents ORDER BY id")
        .fetch_all(pool)
        .await
        .expect("list agents")
}

#[tokio::test]
async fn a_failed_agent_sync_leaves_no_partial_roster() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);
    let pool = connect_test_pool_and_migrate_config(&config, "db::postgres sync tx test pool")
        .await
        .expect("connect and migrate postgres")
        .expect("postgres pool");
    insert_stale_agent_for_sync(&pool, "gone-agent").await;
    sqlx::raw_sql("CREATE FUNCTION refuse_agent_delete() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'injected agent delete fault'; END $$; CREATE TRIGGER refuse_agent_delete BEFORE DELETE ON agents FOR EACH ROW EXECUTE FUNCTION refuse_agent_delete()")
        .execute(&pool)
        .await
        .expect("install delete fault");

    let error = sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .expect_err("the injected delete fault must fail the sync");

    assert!(error.contains("injected agent delete fault"), "{error}");
    assert_eq!(
        agent_ids_after_sync(&pool).await,
        ["gone-agent"],
        "the configured agent's upsert must roll back with the failed sync"
    );

    close_test_pool(pool, "db::postgres sync tx test pool")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
}

#[tokio::test]
async fn postgres_advisory_lock_lease_allows_only_one_live_holder() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);

    let pool =
        connect_test_pool_and_migrate_config(&config, "db::postgres advisory singleton test pool")
            .await
            .expect("connect and migrate postgres")
            .expect("postgres pool");

    let mut first = AdvisoryLockLease::try_acquire(&pool, 91_001, "test advisory lock")
        .await
        .expect("acquire first advisory lock")
        .expect("first advisory lock holder");
    first
        .keepalive()
        .await
        .expect("first advisory lock keepalive");

    let second = AdvisoryLockLease::try_acquire(&pool, 91_001, "test advisory lock")
        .await
        .expect("acquire second advisory lock");
    assert!(second.is_none(), "second holder must be denied");

    first.unlock().await.expect("unlock first advisory lock");

    let third = AdvisoryLockLease::try_acquire(&pool, 91_001, "test advisory lock")
        .await
        .expect("acquire third advisory lock")
        .expect("third advisory lock holder after unlock");
    third.unlock().await.expect("unlock third advisory lock");

    close_test_pool(pool, "db::postgres advisory lock test pool")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
}

#[tokio::test]
async fn postgres_advisory_lock_lease_does_not_exhaust_shared_pool() {
    let test_db = TestDatabase::create().await;
    let mut config = postgres_test_config(&test_db);
    config.database.pool_max = 1;

    let pool = connect_test_pool_and_migrate_config(
        &config,
        "db::postgres advisory pool exhaustion test pool",
    )
    .await
    .expect("connect and migrate postgres")
    .expect("postgres pool");

    let lease = AdvisoryLockLease::try_acquire(&pool, 91_003, "test advisory lock")
        .await
        .expect("acquire advisory lock")
        .expect("advisory lock holder");

    health_check(&pool)
        .await
        .expect("shared pool remains usable while advisory lock is held");

    lease.unlock().await.expect("unlock advisory lock");
    close_test_pool(pool, "db::postgres advisory pool exhaustion test")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
}

#[tokio::test]
async fn postgres_advisory_lock_lease_releases_on_drop_across_separate_pools() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);

    let pool_a =
        connect_test_pool_and_migrate_config(&config, "db::postgres advisory drop test pool A")
            .await
            .expect("connect and migrate postgres pool A")
            .expect("postgres pool A");
    let pool_b =
        connect_test_pool_and_migrate_config(&config, "db::postgres advisory drop test pool B")
            .await
            .expect("connect and migrate postgres pool B")
            .expect("postgres pool B");

    let holder_a = AdvisoryLockLease::try_acquire(&pool_a, 91_002, "test advisory lock")
        .await
        .expect("acquire advisory lock on pool A")
        .expect("pool A advisory lock holder");

    let denied_b = AdvisoryLockLease::try_acquire(&pool_b, 91_002, "test advisory lock")
        .await
        .expect("attempt advisory lock on pool B");
    assert!(
        denied_b.is_none(),
        "pool B must be fenced while pool A holds lock"
    );

    drop(holder_a);

    let holder_b = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(holder) =
                AdvisoryLockLease::try_acquire(&pool_b, 91_002, "test advisory lock")
                    .await
                    .expect("acquire advisory lock on pool B after drop")
            {
                break holder;
            }

            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("pool B advisory lock holder after drop");
    holder_b
        .unlock()
        .await
        .expect("unlock advisory lock on pool B");

    close_test_pool(pool_b, "db::postgres advisory lock pool B")
        .await
        .expect("close pool B");
    close_test_pool(pool_a, "db::postgres advisory lock pool A")
        .await
        .expect("close pool A");
    test_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_startup_advisory_lock_serializes_concurrent_startup_sections() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);

    let pool_a =
        connect_test_pool_and_migrate_config(&config, "db::postgres startup lock test pool A")
            .await
            .expect("connect and migrate postgres pool A")
            .expect("postgres pool A");
    let pool_b =
        connect_test_pool_and_migrate_config(&config, "db::postgres startup lock test pool B")
            .await
            .expect("connect and migrate postgres pool B")
            .expect("postgres pool B");

    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let first_entered = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());

    let pool_a_task = pool_a.clone();
    let active_a = Arc::clone(&active);
    let max_active_a = Arc::clone(&max_active);
    let events_a = Arc::clone(&events);
    let first_entered_a = Arc::clone(&first_entered);
    let release_first_a = Arc::clone(&release_first);
    let config_a = config.clone();
    let first = tokio::spawn(async move {
        with_startup_advisory_lock(&pool_a_task, || async {
            let now = active_a.fetch_add(1, Ordering::SeqCst) + 1;
            max_active_a.fetch_max(now, Ordering::SeqCst);
            events_a.lock().await.push("first-enter");
            first_entered_a.notify_one();
            release_first_a.notified().await;
            startup_reseed(&pool_a_task, &config_a).await?;
            events_a.lock().await.push("first-exit");
            active_a.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        })
        .await
    });

    first_entered.notified().await;

    let pool_b_task = pool_b.clone();
    let active_b = Arc::clone(&active);
    let max_active_b = Arc::clone(&max_active);
    let events_b = Arc::clone(&events);
    let config_b = config.clone();
    let entered = Arc::new(Notify::new());
    let second_entered = entered.clone();
    let second = tokio::spawn(async move {
        with_startup_advisory_lock(&pool_b_task, || async {
            second_entered.notify_one();
            let now = active_b.fetch_add(1, Ordering::SeqCst) + 1;
            max_active_b.fetch_max(now, Ordering::SeqCst);
            events_b.lock().await.push("second-enter");
            startup_reseed(&pool_b_task, &config_b).await?;
            active_b.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        })
        .await
    });

    assert!(
        tokio::time::timeout(Duration::from_millis(100), entered.notified())
            .await
            .is_err(),
        "second startup entered before release"
    );
    assert_eq!(
        active.load(Ordering::SeqCst),
        1,
        "the second startup section must wait while the first lock holder is active"
    );

    release_first.notify_one();
    first
        .await
        .expect("first startup task joins")
        .expect("first startup lock section");
    second
        .await
        .expect("second startup task joins")
        .expect("second startup lock section");

    assert_eq!(
        max_active.load(Ordering::SeqCst),
        1,
        "startup lock must prevent overlapping startup mutation sections"
    );
    assert_eq!(
        events.lock().await.as_slice(),
        ["first-enter", "first-exit", "second-enter"]
    );

    close_test_pool(pool_b, "db::postgres startup lock pool B")
        .await
        .expect("close pool B");
    close_test_pool(pool_a, "db::postgres startup lock pool A")
        .await
        .expect("close pool A");
    test_db.drop().await;
}

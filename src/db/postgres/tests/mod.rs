use super::{
    AdvisoryLockLease, POSTGRES_MIGRATOR, close_test_pool, connect_test_pool_and_migrate_config,
    connect_test_pool_with_max_connections, create_test_database, should_yield_for_counters,
    sync_agents_from_config_pg,
};
use crate::services::settings::startup::startup_reseed;
use crate::test_support::wait::join_within;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Executor as _, PgPool, Row};
use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

struct TestDatabase {
    admin_url: String,
    database_name: String,
    database_url: String,
    base_options: PgConnectOptions,
    base_password: Option<String>,
    cleanup_armed: bool,
}

impl TestDatabase {
    async fn create() -> Self {
        let base = super::postgres_test_database_url_base().unwrap_or_else(|| {
            panic!(
                "db::postgres Config fixtures require POSTGRES_TEST_DATABASE_URL_BASE before CREATE"
            )
        });
        let parsed_base = crate::db::fixture_target::parse_fixture_url(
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
            let mut url = parsed_base.url.clone();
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
            base_password: parsed_base.password,
            cleanup_armed: true,
        }
    }

    async fn drop(mut self) {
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
    // Return join failures to Drop so a timeout can be reported during unwinding.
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

async fn apply_deploy_gate_constraint(pool: &PgPool) -> Result<(), String> {
    let migration = POSTGRES_MIGRATOR
        .iter()
        .find(|migration| migration.version == 100)
        .expect("deploy-gate constraint migration"); // agentdesk-audit: allow-unwrap — embedded migration 0100 is required by this test
    pool.execute(sqlx::AssertSqlSafe(migration.sql.as_ref()))
        .await
        .map(|_| ())
        .map_err(|error| format!("apply deploy-gate constraint migration: {error}"))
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
fn postgres_test_config(test_db: &TestDatabase) -> crate::config::Config {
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
        name: "PG Agent".to_string(),
        name_ko: Some("피지 에이전트".to_string()),
        provider: "codex".to_string(),
        channels: crate::config::AgentChannels::new()
            .with("codex", crate::config::AgentChannel::from("pg-agent-cdx")),
        peer_keywords: Vec::new(),
        peer_directory: true,
        keywords: Vec::new(),
        department: Some("platform".to_string()),
        avatar_emoji: Some(":gear:".to_string()),
        preferred_intake_node_labels: None,
        memory_group: None,
    }];
    config
}

#[test]
fn checksum_resolution_filters_down_migrations_to_avoid_false_positive() {
    // Regression for #1688: applied_migration_checksum_mismatches() builds
    // a `version → expected_checksum` BTreeMap from POSTGRES_MIGRATOR.iter().
    // sqlx yields ReversibleUp + ReversibleDown for the same version, and
    // the applied checksum stored in `_sqlx_migrations` is the Up checksum
    // (sqlx::run_direct skips Down when applying). Without filtering Down
    // out, a Down checksum would shadow the Up in the BTreeMap and the
    // helper would report a false-positive mismatch on every reversible
    // migration in the tree.
    use sqlx::migrate::MigrationType;

    // Identify any reversible pair currently in the tree. As of #1688 this
    // is at least the agent-quality-daily migration (version 13).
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

    // Helper using the same filter as the production code (mirrors sqlx's
    // own `Migrator::run_direct`).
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
async fn deploy_gate_constraint_allows_supported_legacy_values_and_rejects_deploy_gate() {
    let test_db = TestDatabase::create().await;
    let pool = super::connect_test_pool_with_max_connections(
        &test_db.database_url,
        "deploy-gate constraint values",
        4,
    )
    .await
    .expect("connect deploy-gate constraint database");
    super::migrate(&pool)
        .await
        .expect("migrate deploy-gate constraint database");
    seed_auto_queue_run(&pool, "run-values").await;

    for (entry_id, phase_gate_kind) in [
        ("entry-null", None),
        ("entry-blank", Some(" \t\n\r\u{000c}\u{000b}")),
        ("entry-pr-confirm", Some("pr-confirm")),
    ] {
        insert_phase_gate_kind(&pool, entry_id, "run-values", phase_gate_kind)
            .await
            .expect("supported phase-gate kind remains writable");
    }
    for (entry_id, phase_gate_kind) in [
        ("entry-deploy-gate", "deploy-gate"),
        ("entry-deploy-gate-upper", "DEPLOY-GATE"),
        (
            "entry-deploy-gate-whitespace",
            " \t\n\r\u{000c}\u{000b}DePlOy-GaTe\u{000b}\u{000c}\r\n\t ",
        ),
    ] {
        let error = insert_phase_gate_kind(&pool, entry_id, "run-values", Some(phase_gate_kind))
            .await
            .expect_err("deploy-gate variants must be rejected");
        assert_eq!(
            error
                .as_database_error()
                .and_then(|error| error.constraint()),
            Some("auto_queue_entries_deploy_gate_unavailable_check")
        );
    }

    pool.close().await;
    test_db.drop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deploy_gate_constraint_migration_blocks_existing_deploy_gate_rows() {
    let test_db = TestDatabase::create().await;
    let pool = super::connect_test_pool_with_max_connections(
        &test_db.database_url,
        "deploy-gate existing-row migration",
        4,
    )
    .await
    .expect("connect existing-row migration database");
    migrate_through_version(&pool, 99)
        .await
        .expect("migrate existing-row database through 99");
    seed_auto_queue_run(&pool, "run-existing").await;
    insert_phase_gate_kind(
        &pool,
        "entry-existing-deploy-gate",
        "run-existing",
        Some("deploy-gate"),
    )
    .await
    .expect("seed pre-constraint deploy-gate row");

    let error = apply_deploy_gate_constraint(&pool)
        .await
        .expect_err("existing deploy-gate row must block migration");
    assert!(error.contains("auto_queue_entries_deploy_gate_unavailable_check"));
    let constraint_count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*)::BIGINT
             FROM pg_constraint
             WHERE conname = 'auto_queue_entries_deploy_gate_unavailable_check'",
    )
    .fetch_one(&pool)
    .await
    .expect("count rolled-back constraint");
    assert_eq!(constraint_count, 0);

    pool.close().await;
    test_db.drop().await;
}

#[test]
fn background_backpressure_yields_only_at_or_past_budget() {
    // pool_max=18, reserve=6 → background budget=12.
    let max = 18;
    let reserve = 6;
    // Idle pool (in_flight=0) → never yields.
    assert!(!should_yield_for_counters(reserve, 0, 0, max));
    // size grows but all idle → in_flight=0 → no yield.
    assert!(!should_yield_for_counters(reserve, 18, 18, max));
    // in_flight=11 (< budget 12) → no yield.
    assert!(!should_yield_for_counters(reserve, 11, 0, max));
    // in_flight=12 (== budget) → yield (protect the reserved 6).
    assert!(should_yield_for_counters(reserve, 12, 0, max));
    // in_flight=18 (pool fully checked out) → yield.
    assert!(should_yield_for_counters(reserve, 18, 0, max));
    // Mixed: size=15, idle=4 → in_flight=11 < 12 → no yield.
    assert!(!should_yield_for_counters(reserve, 15, 4, max));
    // Mixed: size=15, idle=3 → in_flight=12 == 12 → yield.
    assert!(should_yield_for_counters(reserve, 15, 3, max));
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
            .get("maxRetries")
            .and_then(|value| value.as_u64()),
        Some(3)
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

#[tokio::test]
async fn worker_node_reseed_does_not_clobber_shared_agent_roster() {
    // #3692: a cluster worker/auto node must NOT run the destructive agent
    // sync at boot — doing so would delete leader-owned agents from the
    // shared table and re-add its own, causing roster flip-flop per deploy.
    let test_db = TestDatabase::create().await;
    let mut config = postgres_test_config(&test_db);

    let pool = connect_test_pool_and_migrate_config(
        &config,
        "db::postgres worker-reseed gating test pool",
    )
    .await
    .expect("connect and migrate postgres")
    .expect("postgres pool");

    startup_reseed(&pool, &config).await.expect("leader reseed");
    sqlx::query("DELETE FROM agents WHERE id = 'pg-agent'")
        .execute(&pool)
        .await
        .expect("remove fixture agent");

    // Simulate a leader-owned agent already present in the shared table.
    sqlx::query("INSERT INTO agents (id, name, provider) VALUES ($1, $2, $3)")
        .bind("leader-owned")
        .bind("Leader Owned")
        .bind("claude")
        .execute(&pool)
        .await
        .expect("seed leader-owned agent");

    // This node is a cluster worker: reseed must skip the agent sync.
    config.cluster.enabled = true;
    config.cluster.role = crate::config::ClusterRole::Runner;
    startup_reseed(&pool, &config).await.expect("worker reseed");

    let leader_owned: i64 =
        sqlx::query_scalar("SELECT count(*) FROM agents WHERE id = 'leader-owned'")
            .fetch_one(&pool)
            .await
            .expect("count leader-owned");
    assert_eq!(
        leader_owned, 1,
        "worker reseed must not delete leader-owned agents"
    );
    let own_agent: i64 = sqlx::query_scalar("SELECT count(*) FROM agents WHERE id = 'pg-agent'")
        .fetch_one(&pool)
        .await
        .expect("count pg-agent");
    assert_eq!(
        own_agent, 0,
        "worker reseed must not sync its own config agents into the shared roster"
    );

    close_test_pool(pool, "db::postgres worker-reseed gating test pool")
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
    // After `down`, json_extract is restored verbatim from
    // 0002_sqlite_compat_functions.sql: literal-key navigation only
    // (the path regex `^\$((\.[A-Za-z0-9_]+)*)$` rejects anything with
    // brackets), no jsonpath operators, and IMMUTABLE volatility.
    // Positive case: pure literal-key navigation still works (this is
    // the legacy 0057-era contract we are restoring).
    assert_eq!(down_literal_value.as_deref(), Some("run-object"));
    // Negative cases: bracket paths and lax auto-unwrapping are gone.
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
async fn postgres_startup_reseed_clears_session_fk_for_removed_agent() {
    // Regression: a sessions row on a stale agent used to fail startup with a
    // `sessions_agent_id_fkey` violation, because the sync never cleared sessions.agent_id.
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
async fn agent_sync_keeps_a_removed_agent_that_an_agent_scheduled_message_needs() {
    let test_db = TestDatabase::create().await;
    let config = postgres_test_config(&test_db);
    let pool = connect_test_pool_and_migrate_config(&config, "db::postgres smsg fk test pool")
        .await
        .expect("connect and migrate postgres")
        .expect("postgres pool");
    insert_stale_agent_for_sync(&pool, "gone-agent").await;
    insert_stale_agent_for_sync(&pool, "gone-push").await;
    for (id, kind, agent) in [
        ("m-agent", "agent", "gone-agent"),
        ("m-push", "push", "gone-push"),
    ] {
        sqlx::query(
            "INSERT INTO scheduled_messages
                     (id, content, target_channel_id, delivery_kind, agent_id, scheduled_at)
                 VALUES ($1, 'hi', '123', $2, $3, NOW() + INTERVAL '1 day')",
        )
        .bind(id)
        .bind(kind)
        .bind(agent)
        .execute(&pool)
        .await
        .expect("insert scheduled message");
    }

    sync_agents_from_config_pg(&pool, &config.agents)
        .await
        .expect("an agent-kind scheduled message must not fail the boot sync");

    assert_eq!(
        agent_ids_after_sync(&pool).await,
        ["gone-agent", "pg-agent"]
    );
    let refs: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT id, agent_id FROM scheduled_messages ORDER BY id")
            .fetch_all(&pool)
            .await
            .expect("list scheduled messages");
    assert_eq!(
        refs,
        [
            ("m-agent".to_string(), Some("gone-agent".to_string())),
            ("m-push".to_string(), None),
        ]
    );

    close_test_pool(pool, "db::postgres smsg fk test pool")
        .await
        .expect("close postgres pool");
    test_db.drop().await;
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


use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::{AssertSqlSafe, PgPool};
use std::collections::BTreeMap;
use std::path::Path;

const STATUS_CHECKS: &str = include_str!("../../migrations/postgres/0184_core_status_checks.sql");
const INSERT_AUTO_QUEUE_RUN: &str =
    "INSERT INTO auto_queue_runs (id, status) VALUES ($2, $1) RETURNING id";

struct StatusTable {
    name: &'static str,
    allowed: Vec<&'static str>,
    insert: Option<&'static str>,
}

fn status_tables() -> Vec<StatusTable> {
    vec![
        StatusTable {
            name: "auto_queue_entries",
            allowed: vec![
                "pending",
                "dispatched",
                "done",
                "skipped",
                "failed",
                "user_cancelled",
                "cancelled",
            ],
            insert: Some(
                "INSERT INTO auto_queue_entries (id, status) VALUES ($2, $1) RETURNING id",
            ),
        },
        StatusTable {
            name: "auto_queue_runs",
            allowed: vec![
                "generated",
                "pending",
                "active",
                "paused",
                "restoring",
                "completed",
                "cancelled",
            ],
            insert: Some(INSERT_AUTO_QUEUE_RUN),
        },
        StatusTable {
            name: "message_outbox",
            allowed: vec![
                "pending",
                "held",
                "processing",
                "sent",
                "failed",
                "cancelled",
                "delivered",
            ],
            insert: None,
        },
        StatusTable {
            name: "dispatch_outbox",
            allowed: vec![
                "pending",
                "processing",
                "done",
                "failed",
                "acknowledged",
                "claimed",
            ],
            insert: Some(
                "INSERT INTO dispatch_outbox (dispatch_id, action, status)
                 VALUES ($2, 'status_reaction', $1) RETURNING id::TEXT",
            ),
        },
        StatusTable {
            name: "routines",
            allowed: vec!["enabled", "paused", "detached"],
            insert: Some(
                "INSERT INTO routines (id, script_ref, name, status)
                 VALUES ($2, 'routine.js', $2, $1) RETURNING id",
            ),
        },
        StatusTable {
            name: "routine_runs",
            allowed: vec![
                "running",
                "succeeded",
                "failed",
                "skipped",
                "paused",
                "interrupted",
                "error",
            ],
            insert: Some(
                "INSERT INTO routine_runs (id, routine_id, status)
                 VALUES ($2, 'status-check-routine', $1) RETURNING id",
            ),
        },
    ]
}

async fn insert_row(
    pool: &PgPool,
    insert: &'static str,
    status: &str,
) -> Result<String, sqlx::Error> {
    sqlx::query_scalar(insert)
        .bind(status)
        .bind(uuid::Uuid::new_v4().to_string())
        .fetch_one(pool)
        .await
}

async fn base_row(pool: &PgPool, table: &StatusTable) -> String {
    if let Some(insert) = table.insert {
        return insert_row(pool, insert, table.allowed[0]).await.unwrap();
    }
    let content = uuid::Uuid::new_v4().to_string();
    let id = crate::services::message_outbox::enqueue_outbox_pg_returning_id(
        pool,
        crate::services::message_outbox::OutboxMessage {
            target: "channel:1",
            content: &content,
            bot: "notify",
            source: "routine-runtime",
            reason_code: Some("routine.result"),
            session_key: None,
        },
    )
    .await
    .unwrap()
    .expect("enqueue a message_outbox row");
    id.to_string()
}

async fn set_status(
    pool: &PgPool,
    table: &str,
    id: &str,
    status: &str,
) -> Result<u64, sqlx::Error> {
    let cancelled = if table == "message_outbox" {
        ", cancelled_at = CASE WHEN $1 = 'cancelled' THEN NOW() ELSE cancelled_at END"
    } else {
        ""
    };
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE {table} SET status = $1{cancelled} WHERE id::TEXT = $2"
    )))
    .bind(status)
    .bind(id)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

fn assert_status_check_rejected(result: Result<impl std::fmt::Debug, sqlx::Error>, table: &str) {
    let error = result.expect_err("bogus status must be rejected");
    let db = error.as_database_error().expect("database error");
    assert_eq!(db.code().as_deref(), Some("23514"), "{table}: {db}");
    assert_eq!(
        db.constraint(),
        Some(format!("{table}_status_check").as_str())
    );
}

fn add_statement(table: &str) -> &'static str {
    let head = format!("ALTER TABLE {table}\n");
    let start = STATUS_CHECKS
        .find(&head)
        .unwrap_or_else(|| panic!("0184 has no statement for {table}"));
    let len = STATUS_CHECKS[start..].find(';').unwrap();
    &STATUS_CHECKS[start..start + len]
}

async fn migrated_pool() -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('status-check-routine', 'routine.js', 'status-check-routine')")
        .execute(&pool)
        .await
        .unwrap();
    (db, pool)
}

#[tokio::test]
async fn core_status_checks_admit_every_writer_and_past_value_and_reject_others_pg() {
    let (db, pool) = migrated_pool().await;
    for table in status_tables() {
        let row = base_row(&pool, &table).await;
        for status in &table.allowed {
            if let Some(insert) = table.insert {
                insert_row(&pool, insert, status)
                    .await
                    .unwrap_or_else(|error| panic!("{} INSERT {status}: {error}", table.name));
            }
            let updated = set_status(&pool, table.name, &row, status)
                .await
                .unwrap_or_else(|error| panic!("{} UPDATE {status}: {error}", table.name));
            assert_eq!(updated, 1, "{} UPDATE {status}", table.name);
        }
        if let Some(insert) = table.insert {
            assert_status_check_rejected(insert_row(&pool, insert, "bogus").await, table.name);
        }
        assert_status_check_rejected(
            set_status(&pool, table.name, &row, "bogus").await,
            table.name,
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn core_status_checks_add_over_legacy_rows_and_let_them_move_into_the_set_pg() {
    let (db, pool) = migrated_pool().await;
    for table in status_tables() {
        let row = base_row(&pool, &table).await;
        let name = format!("{}_status_check", table.name);
        sqlx::query(AssertSqlSafe(format!(
            "ALTER TABLE {} DROP CONSTRAINT {name}",
            table.name
        )))
        .execute(&pool)
        .await
        .unwrap();
        set_status(&pool, table.name, &row, "legacy_unknown")
            .await
            .unwrap();
        sqlx::raw_sql(AssertSqlSafe(add_statement(table.name).to_string()))
            .execute(&pool)
            .await
            .unwrap_or_else(|error| panic!("0184 ADD over a legacy {} row: {error}", table.name));
        let validated: bool =
            sqlx::query_scalar("SELECT convalidated FROM pg_constraint WHERE conname = $1")
                .bind(&name)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(!validated, "{name} must stay NOT VALID");
        let updated = set_status(&pool, table.name, &row, table.allowed[0])
            .await
            .unwrap();
        assert_eq!(updated, 1, "{} legacy row moves into the set", table.name);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn auto_queue_run_status_constraint_rejects_new_rows_after_0184_upgrade_pg() {
    let db = TestPostgresDb::create().await;
    let pool =
        crate::db::postgres::connect_test_pool(&db.database_url, "auto-queue run status upgrade")
            .await
            .expect("connect to the empty test database");
    let migrator = sqlx::migrate!("../../migrations/postgres");

    migrator
        .run_to(183, &pool)
        .await
        .expect("apply migrations through 0183");
    let legacy_id = insert_row(&pool, INSERT_AUTO_QUEUE_RUN, "legacy_unknown")
        .await
        .expect("insert a legacy run before the constraint exists");
    migrator
        .run_to(184, &pool)
        .await
        .expect("apply 0184 over the legacy run");

    let validated: bool = sqlx::query_scalar(
        "SELECT convalidated FROM pg_constraint
         WHERE conrelid = 'auto_queue_runs'::regclass
           AND conname = 'auto_queue_runs_status_check'",
    )
    .fetch_one(&pool)
    .await
    .expect("read the CHECK installed by 0184");
    assert!(!validated, "0184 must leave the CHECK NOT VALID");
    let status: String = sqlx::query_scalar("SELECT status FROM auto_queue_runs WHERE id = $1")
        .bind(legacy_id)
        .fetch_one(&pool)
        .await
        .expect("read the legacy run after upgrade");
    assert_eq!(status, "legacy_unknown");
    assert_status_check_rejected(
        insert_row(&pool, INSERT_AUTO_QUEUE_RUN, "legacy_unknown").await,
        "auto_queue_runs",
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn core_status_checks_are_validated_after_full_migration_pg() {
    let (db, pool) = migrated_pool().await;
    let names: Vec<String> = status_tables()
        .iter()
        .map(|table| format!("{}_status_check", table.name))
        .collect();
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT conname::TEXT, convalidated FROM pg_constraint
         WHERE connamespace = 'public'::regnamespace AND conname = ANY($1)
         ORDER BY conname",
    )
    .bind(&names)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), names.len(), "every 0184 CHECK is installed");
    let unvalidated: Vec<&str> = rows
        .iter()
        .filter(|(_, validated)| !validated)
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(
        unvalidated.is_empty(),
        "NOT VALID 0184 CHECKs remain: {unvalidated:?}"
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn session_with_heartbeat_after_close_reappears_after_upgrade_pg() {
    use sqlx::Row;
    let db = TestPostgresDb::create().await;
    let pool =
        crate::db::postgres::connect_test_pool(&db.database_url, "stale session close upgrade")
            .await
            .unwrap();
    let migrator = sqlx::migrate!("../../migrations/postgres");
    migrator.run_to(20261226091000, &pool).await.unwrap();
    sqlx::query(
        "INSERT INTO sessions(session_key, provider, status, last_heartbeat, closed_at) VALUES
         ('reused', 'codex', 'turn_active', '2026-12-26', '2026-08-11'),
         ('closed', 'codex', 'turn_active', '2026-08-10', '2026-08-11'),
         ('equal', 'codex', 'turn_active', '2026-08-11', '2026-08-11'),
         ('unknown', 'codex', 'turn_active', NULL, '2026-08-11'),
         ('already-open', 'codex', 'turn_active', '2026-12-26', NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let listed = || async {
        crate::db::agent_read::list_open_session_rows(&pool)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<String, _>("session_key"))
            .collect::<Vec<_>>()
    };
    let all = || {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT jsonb_agg(to_jsonb(s) ORDER BY id) FROM sessions s",
        )
        .fetch_one(&pool)
    };
    assert_eq!(listed().await, ["already-open"]);
    let mut expected = all().await.unwrap();
    expected[0]["closed_at"] = serde_json::Value::Null;
    migrator.run(&pool).await.unwrap();
    assert_eq!(listed().await, ["reused", "already-open"]);
    assert_eq!(all().await.unwrap(), expected);
    pool.close().await;
    db.drop().await;
}

fn schema_expectations() -> BTreeMap<i64, Vec<String>> {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("migrations/postgres/expectations");
    let mut expected = BTreeMap::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let version = path.file_stem().unwrap().to_str().unwrap().parse().unwrap();
        let objects = serde_json::from_slice(&std::fs::read(&path).unwrap())
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert!(
            expected.insert(version, objects).is_none(),
            "{}: version {version} already has an expectation file",
            path.display()
        );
    }
    expected
}

#[tokio::test]
async fn later_branch_migrations_upgrade_a_main_database_already_at_0161_pg() {
    use crate::db::postgres;
    use sqlx::migrate::Migrator;

    type MigrationRow = (i64, Vec<u8>, bool, chrono::DateTime<chrono::Utc>, i64);
    const RECORDS: &str = "SELECT version, checksum, success, installed_on, execution_time FROM _sqlx_migrations ORDER BY version";
    let fixture = TestPostgresDb::create().await;
    let pool = postgres::connect_test_pool(&fixture.database_url, "main at 0161 upgrade")
        .await
        .unwrap();
    let embedded = sqlx::migrate!("../../migrations/postgres");
    let campaigns = 161;
    let main = Migrator::with_migrations(
        embedded
            .iter()
            .filter(|m| m.version <= campaigns)
            .cloned()
            .collect(),
    );
    main.run(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO pending_dm_replies (source_agent, user_id) VALUES ('legacy-agent', 'legacy-user')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO routines (id, script_ref, name) VALUES ('legacy-routine', 'legacy.js', 'Legacy')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO routine_runs (id, routine_id, status) VALUES ('legacy-run', 'legacy-routine', 'succeeded')")
        .execute(&pool)
        .await
        .unwrap();
    let legacy_layer: i64 = sqlx::query_scalar(
        "WITH manifest AS (
             INSERT INTO prompt_manifests (turn_id, channel_id)
             VALUES ('legacy-byte-count', '42') RETURNING id
         )
         INSERT INTO prompt_manifest_layers
             (manifest_id, layer_name, enabled, chars, content_sha256, content_visibility, full_content)
         SELECT id, 'body', TRUE, 2, 'hash', 'adk_provided', '한글' FROM manifest
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO kv_meta (key, value, expires_at) VALUES
         ('onboarding_command_provider_2', 'codex', NULL),
         ('onboarding_command_token_2', 'legacy-fixture', '2040-01-01 00:00:00+00')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let before = sqlx::query_as::<_, MigrationRow>(RECORDS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(before.last().unwrap().0, campaigns);
    let mut later: Vec<i64> = embedded
        .iter()
        .map(|m| m.version)
        .filter(|v| *v > campaigns)
        .collect();
    later.dedup();
    assert!(!later.is_empty());
    assert_eq!(
        postgres::migration_status(&pool)
            .await
            .unwrap()
            .pending_versions,
        later
    );

    let expected = schema_expectations();
    assert_eq!(
        expected.keys().copied().collect::<Vec<_>>(),
        later,
        "every migration after 0161 needs its own migrations/postgres/expectations/<version>.json"
    );
    let intermediate_versions = [177, 208];
    for version in intermediate_versions {
        Migrator::with_migrations(
            embedded
                .iter()
                .filter(|m| m.version <= version)
                .cloned()
                .collect(),
        )
        .run(&pool)
        .await
        .unwrap();
        assert_schema_objects(&pool, version, &expected[&version]).await;
    }

    postgres::migrate(&pool).await.unwrap();
    let after = sqlx::query_as::<_, MigrationRow>(RECORDS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        after[..before.len()],
        before[..],
        "main's journal stays as it was"
    );
    let appended: Vec<i64> = after[before.len()..].iter().map(|row| row.0).collect();
    assert_eq!(appended, later, "later files apply after 0161, in order");
    for row in &after[before.len()..] {
        let migration = embedded.iter().find(|m| m.version == row.0).unwrap();
        assert!(row.2);
        assert_eq!(row.1.as_slice(), migration.checksum.as_ref());
    }
    for (version, objects) in &expected {
        if !intermediate_versions.contains(version) {
            assert_schema_objects(&pool, *version, objects).await;
        }
    }
    sqlx::query(
        "INSERT INTO provider_session_system_prompts
         (provider, channel_id, provider_session_id, source_turn_id, started_at, system_prompt, anchor_count)
         VALUES ('antigravity', '41', 'agy-session', 'agy-turn', now(), 'launch policy', 0)",
    )
    .execute(&pool)
    .await
    .expect("0244 must allow antigravity session prompts after upgrade");
    sqlx::raw_sql(include_str!(
        "../../migrations/postgres/0237_drop_pending_dm_replies.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();
    assert_schema_objects(&pool, 237, &expected[&237]).await;
    let legacy: (Option<String>, Option<serde_json::Value>, bool) = sqlx::query_as(
        "SELECT routines.execution_node, routine_runs.run_spec, routines.post_prompt
         FROM routines JOIN routine_runs ON routines.id = routine_runs.routine_id
         WHERE routine_runs.id = 'legacy-run'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(legacy, (None, None, true));
    let bytes: i64 =
        sqlx::query_scalar("SELECT original_bytes FROM prompt_manifest_layers WHERE id=$1")
            .bind(legacy_layer)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(bytes, 6);
    let moved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM kv_meta WHERE key = 'onboarding_provider_provider_2'
                        AND value = 'codex' AND expires_at IS NULL)
            AND EXISTS (SELECT 1 FROM kv_meta WHERE key = 'onboarding_provider_token_2'
                        AND value = 'legacy-fixture' AND expires_at = '2040-01-01 00:00:00+00')
            AND NOT EXISTS (SELECT 1 FROM kv_meta WHERE key IN
                            ('onboarding_command_provider_2', 'onboarding_command_token_2'))",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        moved,
        "0239 must rename both secondary keys without changing their values or expiry"
    );

    let previous = Migrator::with_migrations(
        embedded
            .iter()
            .filter(|migration| migration.version != 206)
            .cloned()
            .collect(),
    );
    let mut old_connection = pool.acquire().await.unwrap();
    assert!(matches!(
        previous.run_direct(None, &mut *old_connection, false).await,
        Err(sqlx::migrate::MigrateError::VersionMissing(206))
    ));
    old_connection.close().await.unwrap();
    postgres::migrate(&pool).await.unwrap();
    let status = postgres::migration_status(&pool).await.unwrap();
    assert!(status.pending_versions.is_empty());
    assert!(status.missing_from_resolved.is_empty());
    pool.close().await;
    fixture.drop().await;
}

async fn assert_schema_objects(pool: &PgPool, version: i64, objects: &[String]) {
    for object in objects {
        let (kind, name) = object.split_once(':').unwrap();
        let (kind, want) = match kind.strip_prefix('!') {
            Some(kind) => (kind, false),
            None => (kind, true),
        };
        let query = match kind {
            "table" => "SELECT to_regclass($1) IS NOT NULL",
            "column" => {
                "SELECT EXISTS(SELECT 1 FROM information_schema.columns WHERE table_schema='public' AND table_name=split_part($1,'.',1) AND column_name=split_part($1,'.',2))"
            }
            "not_null_column" => {
                "SELECT EXISTS(SELECT 1 FROM information_schema.columns
                   WHERE table_schema='public' AND table_name=split_part($1,'.',1)
                     AND column_name=split_part($1,'.',2) AND is_nullable='NO')"
            }
            "column_default" => {
                "SELECT EXISTS(SELECT 1 FROM information_schema.columns
                   WHERE table_schema='public' AND table_name=split_part($1,'.',1)
                     AND column_name=split_part($1,'.',2)
                     AND column_default=quote_literal(split_part($1,'.',3)) || '::text')"
            }
            "constraint" => "SELECT EXISTS(SELECT 1 FROM pg_constraint WHERE conname=$1)",
            "enum" => {
                "SELECT EXISTS(SELECT 1 FROM pg_enum
                   WHERE enumtypid=to_regtype(split_part($1, ':', 1))
                     AND enumlabel=split_part($1, ':', 2))"
            }
            "validated_constraint" => {
                "SELECT EXISTS(SELECT 1 FROM pg_constraint
                   WHERE conrelid=to_regclass(split_part($1, ':', 1))
                     AND conname=split_part($1, ':', 2) AND convalidated)"
            }
            "trigger" => {
                "SELECT EXISTS(SELECT 1 FROM pg_trigger
                   WHERE tgrelid=to_regclass(split_part($1, ':', 1))
                     AND tgname=split_part($1, ':', 2) AND tgenabled IN ('O','A'))"
            }
            "function" => "SELECT EXISTS(SELECT 1 FROM pg_proc WHERE proname=$1)",
            "index" => {
                "SELECT EXISTS(SELECT 1 FROM pg_indexes WHERE schemaname='public' AND indexname=$1)"
            }
            other => panic!("{version:04}: unknown schema object kind {other} for {name}"),
        };
        let present: bool = sqlx::query_scalar(query)
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(
            present, want,
            "{version:04} must leave the schema as {object}"
        );
    }
}

#[tokio::test]
async fn timestamp_migrations_apply_in_any_merge_order_pg() {
    use sqlx::migrate::{Migration, MigrationType, Migrator};

    let fixture = TestPostgresDb::create().await;
    let pool =
        crate::db::postgres::connect_test_pool(&fixture.database_url, "timestamp migration order")
            .await
            .unwrap();
    let migration = |version, sql| {
        Migration::new(
            version,
            "merge order".into(),
            MigrationType::Simple,
            sqlx::SqlStr::from_static(sql),
            false,
        )
    };
    let sequential = migration(255, "CREATE TABLE order_sequential (id BIGINT)");
    let early = migration(20261222120000, "CREATE TABLE order_early (id BIGINT)");
    let late = migration(20261222233000, "CREATE TABLE order_late (id BIGINT)");
    let before = vec![sequential.clone(), late.clone()];
    let after = vec![sequential, early, late];
    for migrations in [before, after] {
        let mut connection = pool.acquire().await.unwrap();
        Migrator::with_migrations(migrations)
            .run_direct(None, &mut *connection, false)
            .await
            .unwrap();
    }
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY installed_on")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(applied, [255, 20261222233000, 20261222120000]);
    assert_schema_objects(
        &pool,
        20261222120000,
        &["table:order_early".into(), "table:order_late".into()],
    )
    .await;
    pool.close().await;
    fixture.drop().await;
}

#[tokio::test]
async fn migration_upgrades_main_schema_and_preserves_legacy_records_pg() {
    use crate::db::{campaigns as legacy, postgres};
    use sqlx::migrate::Migrator;

    let fixture = TestPostgresDb::create().await;
    let pool = postgres::connect_test_pool(&fixture.database_url, "server campaign upgrade")
        .await
        .unwrap();
    let embedded = sqlx::migrate!("../../migrations/postgres");
    let version = 161;
    let main = Migrator::with_migrations(
        embedded
            .iter()
            .filter(|m| m.version < version)
            .cloned()
            .collect(),
    );
    let main_max = main.iter().map(|m| m.version).max().unwrap();
    assert_eq!(main_max, 156);
    assert!(version > main_max);
    main.run(&pool).await.unwrap();
    let input = serde_json::from_value(serde_json::json!({
        "title": "Legacy before upgrade", "status": "active", "round": 1,
        "nodes": [{"id": "a", "title": "A", "status": "pending", "stage": "plan", "round": 1}]
    }))
    .unwrap();
    let saved = legacy::create(&pool, "legacy-before-upgrade".into(), input)
        .await
        .unwrap();
    let saved = serde_json::to_value(saved).unwrap();
    type MigrationRow = (i64, Vec<u8>, bool, chrono::DateTime<chrono::Utc>, i64);
    const RECORDS: &str = "SELECT version, checksum, success, installed_on, execution_time FROM _sqlx_migrations ORDER BY version";
    const TABLES: &str = "SELECT COUNT(*) FROM pg_tables WHERE schemaname = 'public' AND tablename LIKE 'server_campaign_%'";
    let before = sqlx::query_as::<_, MigrationRow>(RECORDS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(before.last().unwrap().0, main_max);
    assert!(before.iter().all(|row| row.2));
    assert_eq!(
        sqlx::query_scalar::<_, i64>(TABLES)
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    let mut pending: Vec<i64> = embedded
        .iter()
        .map(|m| m.version)
        .filter(|v| *v >= version)
        .collect();
    pending.dedup();
    assert_eq!(
        postgres::migration_status(&pool)
            .await
            .unwrap()
            .pending_versions,
        pending
    );

    postgres::migrate(&pool).await.unwrap();
    let after = sqlx::query_as::<_, MigrationRow>(RECORDS)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|row| row.0 < version)
            .cloned()
            .collect::<Vec<_>>(),
        before
    );
    let added = after.iter().find(|row| row.0 == version).unwrap();
    let migration = embedded.iter().find(|m| m.version == version).unwrap();
    assert!(added.2);
    assert_eq!(added.1.as_slice(), migration.checksum.as_ref());
    assert_eq!(after.len(), before.len() + pending.len());
    assert_eq!(
        sqlx::query_scalar::<_, i64>(TABLES)
            .fetch_one(&pool)
            .await
            .unwrap(),
        11
    );
    assert_eq!(
        serde_json::to_value(legacy::get(&pool, "legacy-before-upgrade").await.unwrap()).unwrap(),
        saved
    );
    assert_eq!(
        serde_json::to_value(
            legacy::history(&pool, "legacy-before-upgrade")
                .await
                .unwrap()
        )
        .unwrap(),
        serde_json::json!([saved])
    );
    let status = postgres::migration_status(&pool).await.unwrap();
    assert!(status.pending_versions.is_empty());
    assert!(status.missing_from_resolved.is_empty());
    postgres::migrate(&pool).await.unwrap();
    assert_eq!(
        sqlx::query_as::<_, MigrationRow>(RECORDS)
            .fetch_all(&pool)
            .await
            .unwrap(),
        after
    );
    assert!(
        postgres::migration_status(&pool)
            .await
            .unwrap()
            .pending_versions
            .is_empty()
    );
    pool.close().await;
    fixture.drop().await;
}

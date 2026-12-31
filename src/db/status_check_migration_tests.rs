use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::{AssertSqlSafe, PgPool};
use std::collections::BTreeMap;
use std::path::Path;

const STATUS_CHECKS: &str = include_str!("../../migrations/postgres/0184_core_status_checks.sql");
const DROP_RETIRED_TABLES: i64 = 20261230073000;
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
    assert_eq!(rows.len(), names.len(), "every live CHECK is installed");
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
    for session in expected.as_array_mut().unwrap() {
        session["last_closed_turn_nonce"] = serde_json::Value::Null;
    }
    migrator.run(&pool).await.unwrap();
    assert_eq!(listed().await, ["reused", "already-open"]);
    assert_eq!(all().await.unwrap(), expected);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn turn_upgrade_keeps_connected_held_and_recent_sessions_pg() {
    use crate::db::replay_disposition::tests::receipt_on;

    let db = TestPostgresDb::create().await;
    let pool = crate::db::postgres::connect_test_pool(&db.database_url, "turn upgrade")
        .await
        .unwrap();
    let migrator = sqlx::migrate!("../../migrations/postgres");
    migrator.run_to(20261230020200, &pool).await.unwrap();
    let receipt = receipt_on(&pool, "715", "claude", &["321"], "withheld")
        .await
        .unwrap();
    sqlx::query(
        r#"INSERT INTO sessions(session_key,status,active_turn_nonce,hosted_execution,last_heartbeat,current_replay_receipt_id)
        VALUES ('ended','disconnected','a','{"state":"retired"}',now(),NULL),
               ('waiting','idle','b','{"state":"retired"}',now(),NULL),
               ('old','disconnected','c',NULL,now()-interval '2 hours',NULL),
               ('live','disconnected','d','{"state":"bound"}',now()-interval '7 hours',NULL),
               ('held','idle','e','{"state":"retired"}',now(),$1),
               ('recent','disconnected','f',NULL,now(),NULL)"#,
    ).bind(receipt).execute(&pool).await.unwrap();
    migrator.run(&pool).await.unwrap();
    let saved: Vec<String> = sqlx::query_scalar(
        "SELECT session_key || '/' || coalesce(active_turn_nonce,'') || '/' ||
         coalesce(last_closed_turn_nonce,'') FROM sessions ORDER BY session_key",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        saved,
        [
            "ended//a",
            "held/e/",
            "live/d/",
            "old//c",
            "recent/f/",
            "waiting//b"
        ]
    );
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
async fn fresh_database_omits_retired_tables_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let expected = schema_expectations();
    assert_schema_objects(&pool, DROP_RETIRED_TABLES, &expected[&DROP_RETIRED_TABLES]).await;
    pool.close().await;
    db.drop().await;
}

async fn table_counts(pool: &PgPool) -> Result<BTreeMap<String, i64>, sqlx::Error> {
    let mut counts = BTreeMap::new();
    for (table, query) in sqlx::query_as::<_, (String, String)>(
        "SELECT tablename::text, format('SELECT count(*) FROM public.%I', tablename)
         FROM pg_tables WHERE schemaname = 'public' AND tablename <> '_sqlx_migrations'",
    )
    .fetch_all(pool)
    .await?
    {
        let count = sqlx::query_scalar(AssertSqlSafe(query))
            .fetch_one(pool)
            .await?;
        counts.insert(table, count);
    }
    Ok(counts)
}

#[tokio::test]
async fn retiring_tables_is_atomic_and_preserves_other_rows_pg()
-> Result<(), sqlx::migrate::MigrateError> {
    let db = TestPostgresDb::create().await;
    let pool = crate::db::postgres::connect_test_pool(&db.database_url, "retired tables")
        .await
        .unwrap();
    let migrator = sqlx::migrate!("../../migrations/postgres");
    migrator.run_to(20261230042700, &pool).await?;
    sqlx::raw_sql(
        "INSERT INTO kanban_cards(id, title) VALUES ('card', 'keep');
         INSERT INTO auto_queue_runs(id, status) VALUES ('run', 'generated');
         INSERT INTO task_dispatches(id, kanban_card_id) VALUES ('dispatch', 'card');
         INSERT INTO pr_tracking(card_id) VALUES ('card');
         INSERT INTO card_review_state(card_id) VALUES ('card');
         INSERT INTO auto_queue_phase_gates(run_id, phase, dispatch_id) VALUES ('run', 1, 'dispatch');
         INSERT INTO dispatch_delivery_events(dispatch_id, correlation_id, semantic_event_id, status)
             VALUES ('dispatch', 'correlation', 'event', 'sent');
         INSERT INTO dispatch_outbox(dispatch_id, action) VALUES ('dispatch', 'status_reaction');
         INSERT INTO server_campaign_keys(campaign_id) VALUES ('old');
         INSERT INTO intake_outbox(target_instance_id, forwarded_by_instance_id, channel_id,
             user_msg_id, request_owner_id, user_text, turn_kind, agent_id, provider)
             VALUES ('worker', 'leader', '42', '1', '2', 'hello', 'normal', 'agent', 'claude');
         CREATE VIEW keep_dependency AS SELECT * FROM worker_mcp_endpoints",
    ).execute(&pool).await?;
    let mut retained = table_counts(&pool).await?;
    let mut conn = pool.acquire().await?;
    let error = migrator
        .run_direct(Some(DROP_RETIRED_TABLES), &mut *conn, false)
        .await
        .unwrap_err();
    conn.close().await?;
    match error {
        sqlx::migrate::MigrateError::ExecuteMigration(error, DROP_RETIRED_TABLES) => {
            assert_eq!(
                error.as_database_error().unwrap().code().as_deref(),
                Some("2BP01")
            );
        }
        other => panic!("expected a dependent view to block retirement: {other}"),
    }
    assert_eq!(table_counts(&pool).await?, retained);
    sqlx::query("DROP VIEW keep_dependency")
        .execute(&pool)
        .await?;
    let expected = schema_expectations();
    let objects = &expected[&DROP_RETIRED_TABLES];
    let before = retained.len();
    for table in objects.iter().filter_map(|s| s.strip_prefix("!table:")) {
        assert!(
            retained.remove(table).is_some(),
            "missing before upgrade: {table}"
        );
    }
    assert_eq!(before - retained.len(), 40);
    migrator.run_to(DROP_RETIRED_TABLES, &pool).await?;
    assert_schema_objects(&pool, DROP_RETIRED_TABLES, objects).await;
    assert_eq!(table_counts(&pool).await?, retained);
    let occupied: Vec<(String, String)> =
        sqlx::query_as("SELECT * FROM node_execution_occupancy('worker')")
            .fetch_all(&pool)
            .await?;
    assert_eq!(occupied, [("claude".to_string(), "42".to_string())]);
    pool.close().await;
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn one_channel_requires_a_choice_and_survives_rollback_pg()
-> Result<(), sqlx::migrate::MigrateError> {
    use crate::db::agents::{channel_ai, channel_selection, visible};
    use crate::db::postgres::shared_config::Setting;
    use crate::db::session_transcripts::take_closed_channel_prompt;
    use crate::domain::provider::ProviderKind::{Claude, Codex};
    use sqlx::migrate::{MigrateError, Migrator};
    const VERSION: i64 = 20261230132413;
    const PREPARE: &str = include_str!("../../scripts/operations/i12551/prepare.sql");
    const ROLLBACK: &str = include_str!("../../scripts/operations/i12551/rollback.sql");
    let db = TestPostgresDb::create().await;
    let pool = crate::db::postgres::connect_test_pool(&db.database_url, "one channel")
        .await
        .unwrap();
    let migrator = sqlx::migrate!("../../migrations/postgres");
    Migrator::with_migrations(
        migrator
            .iter()
            .filter(|m| m.version != VERSION && m.version <= 20261230150000)
            .cloned()
            .collect(),
    )
    .run(&pool)
    .await?;
    sqlx::raw_sql(
        r#"INSERT INTO agents (id, name, discord_channel_id, discord_channel_alt,
              discord_channel_cc, discord_channel_cdx, provider_channels)
           VALUES ('team','Team','41','42','41','42','{"antigravity":"43"}'),
                  ('offline','Offline',NULL,NULL,NULL,NULL,NULL);
           INSERT INTO session_transcripts (turn_id, agent_id, channel_id, user_message, assistant_message)
           VALUES ('before-move', 'team', '42', 'question', 'answer')"#,
    )
    .execute(&pool)
    .await?;
    let before = || {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT jsonb_agg(to_jsonb(a) ORDER BY a.id) FROM agents a",
        )
        .fetch_one(&pool)
    };
    let original = before().await?;
    let mut conn = pool.acquire().await?;
    let failure = migrator
        .run_direct(Some(VERSION), &mut *conn, false)
        .await
        .unwrap_err();
    conn.close().await?;
    match failure {
        MigrateError::ExecuteMigration(e, VERSION) => {
            assert_eq!(
                e.as_database_error().unwrap().code().as_deref(),
                Some("P0001")
            );
        }
        other => panic!("expected the multi-channel guard: {other}"),
    }
    assert_eq!(before().await?, original);
    let pending = Setting("i12551_handover", "43:team");
    for (apply, rollback) in [(false, true), (true, true), (true, false)] {
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(
            "CREATE TEMP TABLE keep_channel (id text, keep_id text) ON COMMIT DROP;
                       INSERT INTO keep_channel VALUES ('team','43'),('offline',NULL)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::raw_sql(PREPARE).execute(&mut *tx).await?;
        tx.commit().await?;
        assert!(pending.read(&pool).await?.is_some());
        if apply {
            migrator.run_to(VERSION, &pool).await?;
            let channels = sqlx::query_scalar::<_, Option<String>>(
                "SELECT discord_channel_id FROM agents ORDER BY id",
            )
            .fetch_all(&pool)
            .await?;
            assert_eq!(channels, [None, Some("43".to_owned())]);
            if !rollback {
                let old = take_closed_channel_prompt(&pool, "team", "43", &["43".into()], 3)
                    .await
                    .unwrap()
                    .expect("prepared handover");
                assert_eq!(old.lookup_turn, "before-move");
                assert!(pending.read(&pool).await?.is_none());
            }
            assert_schema_objects(&pool, VERSION, &schema_expectations()[&VERSION]).await;
            assert_eq!(channel_selection(&pool, 43).await.unwrap(), None);
            assert_eq!(channel_selection(&pool, 44).await.unwrap(), None);
            assert_eq!(
                channel_ai(&pool, 43, 43, &Claude, None).await.unwrap(),
                Claude
            );
            if rollback {
                Setting("discord:last_session", "43")
                    .put(&pool, "keep", true)
                    .await?;
                visible(&pool, 43, Claude.as_str(), &[55], None)
                    .await
                    .unwrap();
                channel_ai(&pool, 43, 43, &Claude, Some(&Codex))
                    .await
                    .unwrap();
                assert_eq!(
                    channel_ai(&pool, 44, 43, &Claude, None).await.unwrap(),
                    Codex
                );
            }
        }
        if rollback {
            let selections = sqlx::query_scalar::<_, serde_json::Value>(
                "SELECT to_jsonb(k) FROM kv_meta k WHERE setting_name='channel_ai' ORDER BY key",
            )
            .fetch_all(&pool)
            .await?;
            let mut tx = pool.begin().await?;
            sqlx::raw_sql(ROLLBACK).execute(&mut *tx).await?;
            tx.commit().await?;
            assert!(pending.read(&pool).await?.is_none());
            assert_eq!(before().await?, original);
            if apply {
                let archive = sqlx::query_scalar::<_, serde_json::Value>(
                    "SELECT entry FROM i12551_channel_ai_archive ORDER BY entry->>'key'",
                )
                .fetch_all(&pool)
                .await?;
                assert_eq!(selections.len(), 2);
                assert_eq!(archive, selections);
                assert_eq!(
                    Setting("discord:last_session", "43")
                        .read(&pool)
                        .await?
                        .as_deref(),
                    Some("keep")
                );
            }
        }
    }
    pool.close().await;
    db.drop().await;
    Ok(())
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
    let intermediate_versions = [
        177,
        181,
        183,
        184,
        187,
        188,
        189,
        198,
        208,
        225,
        255,
        20261224171500,
    ];
    for version in intermediate_versions {
        embedded.run_to(version, &pool).await.unwrap();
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
    let campaign_table_count = || sqlx::query_scalar::<_, i64>(TABLES).fetch_one(&pool);
    assert_eq!(campaign_table_count().await.unwrap(), 0);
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

    embedded.run_to(version, &pool).await.unwrap();
    assert_eq!(campaign_table_count().await.unwrap(), 11);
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
    assert_eq!(campaign_table_count().await.unwrap(), 0);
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

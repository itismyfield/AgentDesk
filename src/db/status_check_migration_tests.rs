use crate::db::auto_queue::run_status::ACTIVATE_ELIGIBLE_RUN_STATUSES;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::db::auto_queue::{
    ENTRY_STATUS_DISPATCHED, ENTRY_STATUS_DONE, ENTRY_STATUS_FAILED, ENTRY_STATUS_PENDING,
    ENTRY_STATUS_SKIPPED, ENTRY_STATUS_USER_CANCELLED,
};
use sqlx::{AssertSqlSafe, PgPool};

const STATUS_CHECKS: &str = include_str!("../../migrations/postgres/0184_core_status_checks.sql");
const INSERT_AUTO_QUEUE_RUN: &str =
    "INSERT INTO auto_queue_runs (id, status) VALUES ($2, $1) RETURNING id";

struct StatusTable {
    name: &'static str,
    allowed: Vec<&'static str>,
    /// `$1` is the status and `$2` a unique key; returns the row id as text. `None` means
    /// raw INSERT is closed by the repository guard, so rows come from the service helper.
    insert: Option<&'static str>,
}

fn status_tables() -> Vec<StatusTable> {
    let mut runs = ACTIVATE_ELIGIBLE_RUN_STATUSES.to_vec();
    runs.extend(["completed", "cancelled"]);
    vec![
        StatusTable {
            name: "auto_queue_entries",
            allowed: vec![
                ENTRY_STATUS_PENDING,
                ENTRY_STATUS_DISPATCHED,
                ENTRY_STATUS_DONE,
                ENTRY_STATUS_SKIPPED,
                ENTRY_STATUS_FAILED,
                ENTRY_STATUS_USER_CANCELLED,
                "cancelled",
            ],
            insert: Some(
                "INSERT INTO auto_queue_entries (id, status) VALUES ($2, $1) RETURNING id",
            ),
        },
        StatusTable {
            name: "auto_queue_runs",
            allowed: runs,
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
async fn operator_acknowledge_of_failed_dispatch_outbox_rows_passes_the_status_check_pg() {
    let (db, pool) = migrated_pool().await;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO dispatch_outbox (dispatch_id, action, status)
         VALUES ('status-check-ack', 'status_reaction', 'failed') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let acknowledged =
        crate::services::health_diagnostics::acknowledge_failed_dispatch_outbox_rows(
            &pool,
            &[id],
            "status check",
        )
        .await
        .unwrap();
    assert_eq!(acknowledged, vec![id]);
    let status: String = sqlx::query_scalar("SELECT status FROM dispatch_outbox WHERE id = $1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "acknowledged");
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

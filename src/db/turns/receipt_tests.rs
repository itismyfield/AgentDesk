use crate::db::turns::*;
use chrono::{DateTime, Duration, SubsecRound, Utc};
use sqlx::PgPool;

/// Postgres keeps microseconds; instants compared after a round trip are taken at that precision.
fn now_us() -> DateTime<Utc> {
    Utc::now().trunc_subsecs(6)
}

async fn database(
    prefix: &str,
) -> (
    crate::dispatch::test_support::DispatchPostgresTestDb,
    PgPool,
) {
    let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(prefix, "turn receipts")
        .await;
    let pool = db.connect_and_migrate().await;
    (db, pool)
}

fn receipt<'a>(
    turn_id: &'a str,
    origins: &'a [String],
    outcome: TerminalOutcome,
    confirmed_at: DateTime<Utc>,
) -> TurnReceipt<'a> {
    TurnReceipt {
        turn_id,
        channel_id: "7340",
        agent_id: Some("receipt-agent"),
        provider: "claude",
        session_key: Some("receipt-session"),
        started_at: None,
        consumed_origin_ids: origins,
        outcome,
        confirmed_at,
    }
}

type Stored = (Vec<String>, Option<String>, Option<DateTime<Utc>>);

async fn stored(pool: &PgPool, table: &str, turn_id: &str) -> Stored {
    let sql = match table {
        "turns" => {
            "SELECT consumed_origin_ids, terminal_outcome, terminal_confirmed_at FROM turns WHERE turn_id = $1"
        }
        "turns_archive" => {
            "SELECT consumed_origin_ids, terminal_outcome, terminal_confirmed_at FROM turns_archive WHERE turn_id = $1"
        }
        other => panic!("unknown table {other}"),
    };
    sqlx::query_as(sql)
        .bind(turn_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn origins(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

/// A second terminal for the same execution keeps the first outcome and instant; its origins
/// join the first, and replaying either write changes nothing.
#[tokio::test]
async fn first_terminal_wins_origins_accumulate_and_replays_are_idempotent_pg() {
    let (db, pool) = database("turn_receipt_first").await;
    let first_at = now_us() - Duration::seconds(30);
    let (a, b) = (origins(&["G-a"]), origins(&["G-b", "G-a"]));
    let first = receipt("discord:7340:1", &a, TerminalOutcome::Completed, first_at);
    let second = receipt("discord:7340:1", &b, TerminalOutcome::Cancelled, now_us());
    record_turn_receipt(&pool, &first).await.unwrap();
    record_turn_receipt(&pool, &second).await.unwrap();
    let expected = (
        origins(&["G-a", "G-b"]),
        Some("completed".to_string()),
        Some(first_at),
    );
    assert_eq!(stored(&pool, "turns", "discord:7340:1").await, expected);
    record_turn_receipt(&pool, &first).await.unwrap();
    record_turn_receipt(&pool, &second).await.unwrap();
    assert_eq!(stored(&pool, "turns", "discord:7340:1").await, expected);
    pool.close().await;
    db.drop().await;
}

/// Retention moves an aged receipt to the archive with the same three columns, and the origin
/// lookup still finds it there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retention_keeps_receipt_columns_and_the_origin_lookup_reads_the_archive_pg() {
    let (db, pool) = database("turn_receipt_retention").await;
    let ids = origins(&["G-aged", "G-aged-2"]);
    let aged = now_us() - Duration::days(91);
    let turn = "discord:7340:91";
    record_turn_receipt(&pool, &receipt(turn, &ids, TerminalOutcome::Failed, aged))
        .await
        .unwrap();
    let before = stored(&pool, "turns", turn).await;
    crate::services::maintenance::jobs::db_retention::db_retention_job(&pool, false)
        .await
        .unwrap();
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM turns WHERE turn_id = $1")
        .bind(turn)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0, "the aged row left the hot table");
    assert_eq!(stored(&pool, "turns_archive", turn).await, before);
    let found = find_origin_receipt(&pool, "G-aged-2", "receipt-agent", &[])
        .await
        .unwrap()
        .expect("an archived receipt is still found");
    assert_eq!(
        (found.turn_id.as_str(), found.terminal_outcome.as_str()),
        (turn, "failed")
    );
    pool.close().await;
    db.drop().await;
}

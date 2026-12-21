//! `relay_dead_letter` table primitives — #4260 durable dead-letter sink for
//! the silent message-loss vectors (catch-up "too old" drop + intervention-queue
//! capacity-overflow evict). Preserves dropped content for operator recovery.
//!
//! Hot-path callers use [`record_detached`]. Catch-up awaits bounded durable
//! recording before retiring an input from its scanner frontier.
//!
//! Retention (#4260 dual-review r1, opus#2): the table is self-maintaining —
//! after each successful recording, a spawned task best-effort
//! DELETEs rows older than [`RETENTION_DAYS`], so no separate maintenance job
//! is needed and the table cannot grow unboundedly.
//!
//! Outbox terminal failures (loss vector 3) are NOT recorded here: the
//! `message_outbox` row already flips to `status='failed'` and serves as its
//! own natural dead-letter (migration 0001). That vector only gains a
//! notification (see `server::outbox_delivery_alert`).

use sqlx::PgPool;

/// Loss-vector discriminators for the `kind` column. Constants so the producer
/// sites and tests share one spelling.
pub const KIND_CATCH_UP_TOO_OLD: &str = "catch_up_too_old";
pub const KIND_QUEUE_OVERFLOW: &str = "queue_overflow";
/// Terminal frame body that ended with no delivery owner (sink did not deliver,
/// soft-terminal authority denied). Sole writer is `#[cfg(unix)]`.
#[cfg_attr(not(unix), allow(dead_code))]
pub const KIND_TERMINAL_NO_DELIVERY_OWNER: &str = "terminal_no_delivery_owner";
/// Self-maintenance horizon: rows older than this are pruned opportunistically
/// after each successful insert.
pub(crate) const RETENTION_DAYS: i64 = 30;

/// Owned payload for one dead-letter row. `content`/`reason` are required;
/// `author_id`/`message_id` are optional because a queue-overflow evict may
/// carry a merged intervention with no single resolvable source message.
#[derive(Clone, Debug)]
pub struct RelayDeadLetterRecord {
    pub kind: String,
    pub channel_id: String,
    pub author_id: Option<String>,
    pub message_id: Option<String>,
    pub content: String,
    pub reason: String,
}

/// INSERT one dead-letter row, returning its id. Prefer [`record_detached`] on
/// the hot path; this variant surfaces the error for tests and callers that
/// want the id.
pub async fn insert(pool: &PgPool, record: &RelayDeadLetterRecord) -> Result<i64, sqlx::Error> {
    insert_with_outcome(pool, record).await.map(|(id, _)| id)
}

async fn insert_with_outcome(
    pool: &PgPool,
    record: &RelayDeadLetterRecord,
) -> Result<(i64, bool), sqlx::Error> {
    if record.kind == KIND_CATCH_UP_TOO_OLD
        && let Some(message_id) = record.message_id.as_deref()
    {
        let mut tx = pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL statement_timeout = '3s'")
            .execute(&mut *tx)
            .await?;
        let key = format!(
            "{}:{}{}:{}",
            record.channel_id.len(),
            record.channel_id,
            message_id.len(),
            message_id
        );
        sqlx::query("SELECT pg_advisory_xact_lock(7441, hashtext($1))")
            .bind(key)
            .execute(&mut *tx)
            .await?;
        // A separate statement takes a fresh snapshot after the preceding writer commits.
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM relay_dead_letter
             WHERE kind=$1 AND channel_id=$2 AND message_id=$3 ORDER BY id LIMIT 1",
        )
        .bind(&record.kind)
        .bind(&record.channel_id)
        .bind(message_id)
        .fetch_optional(&mut *tx)
        .await?;
        let id = match existing {
            Some(id) => id,
            None => insert_on(&mut tx, record).await?,
        };
        tx.commit().await?;
        return Ok((id, existing.is_none()));
    }
    let mut connection = pool.acquire().await?;
    insert_on(&mut connection, record)
        .await
        .map(|id| (id, true))
}

async fn insert_on(
    connection: &mut sqlx::PgConnection,
    record: &RelayDeadLetterRecord,
) -> Result<i64, sqlx::Error> {
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO relay_dead_letter
            (kind, channel_id, author_id, message_id, content, reason)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id",
    )
    .bind(&record.kind)
    .bind(&record.channel_id)
    .bind(record.author_id.as_deref())
    .bind(record.message_id.as_deref())
    .bind(&record.content)
    .bind(&record.reason)
    .fetch_one(connection)
    .await?;
    Ok(id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TooOldRecordOutcome {
    Inserted,
    Existing,
}

/// A missing pool or failed commit cannot retire an unpreserved catch-up input.
pub async fn record_too_old(
    pool: Option<&PgPool>,
    record: RelayDeadLetterRecord,
) -> Option<TooOldRecordOutcome> {
    let pool = pool?;
    match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        insert_with_outcome(pool, &record),
    )
    .await
    {
        Ok(Ok((_, inserted))) => {
            let pool = pool.clone();
            tokio::spawn(async move {
                if let Err(error) = prune_expired(&pool).await {
                    tracing::warn!(
                        "[dlq] failed to prune expired relay dead-letter rows (best-effort): {error}"
                    );
                }
            });
            Some(if inserted {
                TooOldRecordOutcome::Inserted
            } else {
                TooOldRecordOutcome::Existing
            })
        }
        result => {
            tracing::warn!(kind = %record.kind, channel_id = %record.channel_id,
                error = ?result, "[dlq] catch-up input not durably preserved; retaining scanner frontier");
            None
        }
    }
}

/// Best-effort retention sweep: DELETE rows older than [`RETENTION_DAYS`].
/// Returns the number of pruned rows.
pub(crate) async fn prune_expired(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "DELETE FROM relay_dead_letter
          WHERE created_at < NOW() - ($1::BIGINT * INTERVAL '1 day')",
    )
    .bind(RETENTION_DAYS)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Fire-and-forget dead-letter recording: the INSERT (and the opportunistic
/// retention sweep after a successful insert) run on a detached `tokio::spawn`,
/// so the origin path never awaits a PG pool acquire. Failures only warn-log —
/// a broken DLQ write cannot compound the original loss. A `None` pool (no PG
/// configured) is a silent no-op. Logs the channel under the relay's standard
/// `channel_id` field (#4218 drift gate). Returns the join handle so tests can
/// await completion deterministically; production callers drop it.
pub fn record_detached(
    pool: Option<&PgPool>,
    record: RelayDeadLetterRecord,
) -> Option<tokio::task::JoinHandle<()>> {
    record_detached_reporting(pool, record, |_| {})
}

/// [`record_detached`] that also reports whether the row landed: `on_recorded(false)`
/// when there is no pool or the INSERT fails, `on_recorded(true)` after a successful write.
pub fn record_detached_reporting(
    pool: Option<&PgPool>,
    record: RelayDeadLetterRecord,
    on_recorded: impl FnOnce(bool) + Send + 'static,
) -> Option<tokio::task::JoinHandle<()>> {
    let Some(pool) = pool.cloned() else {
        on_recorded(false);
        return None;
    };
    Some(tokio::spawn(async move {
        match insert(&pool, &record).await {
            Ok(_) => {
                on_recorded(true);
                // Self-maintenance piggybacks on write traffic: no writes ⇒ no
                // growth ⇒ nothing to prune.
                if let Err(error) = prune_expired(&pool).await {
                    tracing::warn!(
                        "[dlq] failed to prune expired relay dead-letter rows (best-effort): {error}"
                    );
                }
            }
            Err(error) => {
                on_recorded(false);
                tracing::warn!(
                    kind = %record.kind,
                    channel_id = %record.channel_id,
                    "[dlq] failed to record relay dead-letter (best-effort): {error}"
                );
            }
        }
    }))
}

#[cfg(test)]
const REDELIVERY_CLAIMED: &str = "claimed";

#[cfg(test)]
mod migration_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Row;

    pub(super) const REDELIVERY_DELIVERED: &str = "delivered";
    pub(super) const REDELIVERY_SUPERSEDED: &str = "superseded";
    pub(super) const REDELIVERY_DECLINED: &str = "declined";
    pub(super) const REDELIVERY_PENDING: &str = "pending";

    fn terminal_row(content: &str) -> RelayDeadLetterRecord {
        RelayDeadLetterRecord {
            kind: KIND_TERMINAL_NO_DELIVERY_OWNER.to_string(),
            channel_id: "5551".to_string(),
            author_id: None,
            message_id: Some("7001".to_string()),
            content: content.to_string(),
            reason: "r".to_string(),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn redelivery_state_check_rejects_unknown_values_pg() {
        let pg_db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_relay_dlq_state_check",
            "relay dead letter redelivery state check",
        )
        .await;
        let pool = pg_db.connect_and_migrate().await;
        let validated: bool = sqlx::query_scalar(
            "SELECT convalidated FROM pg_constraint \
             WHERE conrelid = 'relay_dead_letter'::regclass \
               AND conname = 'relay_dead_letter_redelivery_state_check'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            validated,
            "existing rows must be validated after head migrations"
        );

        let id = insert(&pool, &terminal_row("state contract"))
            .await
            .unwrap();

        let states = [
            REDELIVERY_PENDING,
            REDELIVERY_CLAIMED,
            REDELIVERY_DELIVERED,
            REDELIVERY_DECLINED,
            REDELIVERY_SUPERSEDED,
        ];
        for state in states {
            sqlx::query("UPDATE relay_dead_letter SET redelivery_state = $2 WHERE id = $1")
                .bind(id)
                .bind(state)
                .execute(&pool)
                .await
                .unwrap();
        }
        let error = sqlx::query("UPDATE relay_dead_letter SET redelivery_state = $2 WHERE id = $1")
            .bind(id)
            .bind("pendign")
            .execute(&pool)
            .await
            .expect_err("unknown state must fail at write time");
        assert_eq!(
            error.as_database_error().and_then(|db| db.constraint()),
            Some("relay_dead_letter_redelivery_state_check")
        );
        let error = sqlx::query(
            "INSERT INTO relay_dead_letter (kind, channel_id, content, reason, redelivery_state) \
             VALUES ($1, '5551', 'unknown state', 'state contract', 'pendign')",
        )
        .bind(KIND_TERMINAL_NO_DELIVERY_OWNER)
        .execute(&pool)
        .await
        .expect_err("unknown state must also fail on insert");
        assert_eq!(
            error.as_database_error().and_then(|db| db.constraint()),
            Some("relay_dead_letter_redelivery_state_check")
        );
        let state: String =
            sqlx::query_scalar("SELECT redelivery_state FROM relay_dead_letter WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, REDELIVERY_SUPERSEDED);

        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn insert_read_back_detached_and_retention_roundtrip_pg() {
        let pg_db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_relay_dead_letter",
            "relay dead letter roundtrip",
        )
        .await;
        let pool = pg_db.connect_and_migrate().await;

        // Vector 1: catch-up too-old drop with a full author + message id.
        let too_old = RelayDeadLetterRecord {
            kind: KIND_CATCH_UP_TOO_OLD.to_string(),
            channel_id: "123".to_string(),
            author_id: Some("456".to_string()),
            message_id: Some("789".to_string()),
            content: "lost message body".to_string(),
            reason: "age_secs=420 > max_age_secs=300".to_string(),
        };
        let id = insert(&pool, &too_old).await.expect("insert too-old row");
        assert!(id > 0);

        let row = sqlx::query(
            "SELECT kind, channel_id, author_id, message_id, content, reason
               FROM relay_dead_letter WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .expect("read too-old row");
        assert_eq!(
            row.try_get::<String, _>("kind").unwrap(),
            KIND_CATCH_UP_TOO_OLD
        );
        assert_eq!(row.try_get::<String, _>("channel_id").unwrap(), "123");
        assert_eq!(
            row.try_get::<Option<String>, _>("author_id").unwrap(),
            Some("456".to_string())
        );
        assert_eq!(
            row.try_get::<Option<String>, _>("message_id").unwrap(),
            Some("789".to_string())
        );
        assert_eq!(
            row.try_get::<String, _>("content").unwrap(),
            "lost message body"
        );

        // Vector 2: queue-overflow evict with NULL author/message id must persist.
        let overflow = RelayDeadLetterRecord {
            kind: KIND_QUEUE_OVERFLOW.to_string(),
            channel_id: "999".to_string(),
            author_id: None,
            message_id: None,
            content: "overflowed intervention text".to_string(),
            reason: "intervention queue overflow (drop-oldest)".to_string(),
        };
        let overflow_id = insert(&pool, &overflow).await.expect("insert overflow row");
        let author: Option<String> =
            sqlx::query_scalar("SELECT author_id FROM relay_dead_letter WHERE id = $1")
                .bind(overflow_id)
                .fetch_one(&pool)
                .await
                .expect("read overflow author");
        assert_eq!(author, None);

        // Detached path: spawns and completes; None pool is a no-spawn no-op.
        let handle =
            record_detached(Some(&pool), too_old.clone()).expect("live pool must spawn a task");
        handle.await.expect("detached DLQ task must not panic");
        assert!(
            record_detached(None, too_old.clone()).is_none(),
            "no pool ⇒ no spawned task"
        );

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM relay_dead_letter")
            .fetch_one(&pool)
            .await
            .expect("count rows");
        assert_eq!(count, 2, "detached TooOld reuses the explicit row");

        // Retention (#4260 dual r1 opus#2): age one row past the horizon; the
        // next detached record must sweep it within the same spawned task.
        sqlx::query(
            "UPDATE relay_dead_letter
                SET created_at = NOW() - INTERVAL '31 days'
              WHERE id = $1",
        )
        .bind(id)
        .execute(&pool)
        .await
        .expect("age a row past retention");
        let handle = record_detached(Some(&pool), overflow.clone()).expect("spawn retention pass");
        handle
            .await
            .expect("detached retention task must not panic");
        let expired_left: i64 =
            sqlx::query_scalar("SELECT COUNT(*)::bigint FROM relay_dead_letter WHERE id = $1")
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("count expired row");
        assert_eq!(expired_left, 0, "31-day-old row must be pruned");
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM relay_dead_letter")
            .fetch_one(&pool)
            .await
            .expect("count remaining rows");
        assert_eq!(remaining, 2, "fresh rows survive the sweep (+1 new insert)");

        pool.close().await;
        pg_db.drop().await;
    }
}

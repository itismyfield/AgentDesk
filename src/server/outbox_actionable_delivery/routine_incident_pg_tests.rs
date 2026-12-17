//! The routine failure incident row through the real outbox drain against PostgreSQL: posting
//! before the post, ack on a real message id, and no repost once the post may have been sent.
use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use sqlx::PgPool;

use crate::db::test_postgres_db::TestPostgresDb;
use crate::server::drain_message_outbox_batch_once;
use crate::services::message_outbox::{self, OutboxMessage, routine_incident};
const INCIDENT: &str = "routine_failure_incident";
const INPUT: &str = "routine_input";

async fn setup() -> (TestPostgresDb, PgPool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_cc)
         VALUES ('boot-agent', 'boot agent', 'claude', '6551001')",
    )
    .execute(&pool)
    .await
    .unwrap();
    (db, pool)
}

async fn incident(pool: &PgPool, name: &str) -> i64 {
    message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: "agent:boot-agent",
            content: "routine failure",
            bot: "announce",
            source: "routine-runtime",
            reason_code: Some(INCIDENT),
            session_key: Some(name),
        },
    )
    .await
    .unwrap()
}

async fn input(pool: &PgPool, name: &str) -> i64 {
    let mut tx = pool.begin().await.unwrap();
    let row = message_outbox::enqueue_outbox_pg_on_tx(
        &mut tx,
        OutboxMessage {
            target: "channel:6551001",
            content: "routine input",
            bot: "announce",
            source: "routine-runtime",
            reason_code: Some(INPUT),
            session_key: Some(name),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    row
}

/// One drain whose incident sends answer `(status, body)`; returns the transport state each
/// incident send saw in PostgreSQL. `lose_lease` moves the claim so the ack cannot be stored.
async fn drain(pool: &PgPool, status: &str, body: &str, lose_lease: bool) -> Vec<Option<String>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let reply = (status.to_string(), body.to_string());
    let (observed, db) = (seen.clone(), pool.clone());
    drain_message_outbox_batch_once(pool, Some("incident-test"), move |row| {
        let (reply, observed, db) = (reply.clone(), observed.clone(), db.clone());
        async move {
            if !matches!(row.reason_code.as_deref(), Some(INCIDENT | INPUT)) {
                return ("200 OK".to_string(), String::new());
            }
            let state: Option<String> =
                sqlx::query_scalar("SELECT transport_state FROM message_outbox WHERE id = $1")
                    .bind(row.id)
                    .fetch_one(&db)
                    .await
                    .unwrap();
            observed.lock().unwrap().push(state);
            if lose_lease {
                sqlx::query(
                    "UPDATE message_outbox SET claimed_at = claimed_at - INTERVAL '1 hour'
                     WHERE id = $1",
                )
                .bind(row.id)
                .execute(&db)
                .await
                .unwrap();
            }
            reply
        }
    })
    .await;
    seen.lock().unwrap().clone()
}

/// `(status, transport_state, transport_message_id)`.
async fn state(pool: &PgPool, id: i64) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT status, transport_state, transport_message_id FROM message_outbox WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn posting() -> Vec<Option<String>> {
    vec![Some("posting".into())]
}

fn held(state: &str) -> (String, Option<String>, Option<String>) {
    ("held".into(), Some(state.into()), None)
}

#[tokio::test(flavor = "current_thread")]
async fn incident_ack_stores_the_message_id_and_never_reads_as_a_linked_turn_pg() {
    let (db, pool) = setup().await;
    let row = incident(&pool, "acked").await;
    let runs_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routine_runs")
        .fetch_one(&pool)
        .await
        .unwrap();

    let ack = r#"{"ok":true,"message_id":"1500"}"#;
    assert_eq!(drain(&pool, "200 OK", ack, false).await, posting());
    assert_eq!(
        state(&pool, row).await,
        ("sent".into(), Some("acked".into()), Some("1500".into()))
    );
    let owners: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM intake_session_owners")
        .fetch_one(&pool)
        .await
        .unwrap();
    let runs_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM routine_runs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((owners, runs_after), (0, runs_before));
    assert_eq!(drain(&pool, "200 OK", ack, false).await, []);

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_post_that_may_have_been_sent_closes_unconfirmed_and_keeps_its_fence_pg() {
    let (db, pool) = setup().await;
    let row = incident(&pool, "unknown").await;
    assert_eq!(
        drain(&pool, "500 Internal Server Error", "timeout", false).await,
        posting()
    );
    assert_eq!(state(&pool, row).await, held("unknown"));
    // 200 without a real message id is not an ack.
    let skipped = incident(&pool, "skipped").await;
    let skip = r#"{"ok":true,"message_id":"","delivery":"skipped"}"#;
    assert_eq!(drain(&pool, "200 OK", skip, false).await, posting());
    assert_eq!(state(&pool, skipped).await, held("unknown"));

    // No drain, activation, cancel, GC or failure write reopens or drops the fence.
    sqlx::query("UPDATE message_outbox SET next_attempt_at = NULL")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(drain(&pool, "200 OK", "{}", false).await, []);
    assert!(
        !message_outbox::activate_staged_outbox_pg(&pool, row)
            .await
            .unwrap()
    );
    assert!(
        !message_outbox::activate_or_confirm_staged_outbox_pg(&pool, row)
            .await
            .unwrap()
    );
    assert!(
        !message_outbox::cancel_staged_outbox_pg(&pool, row)
            .await
            .unwrap()
    );
    message_outbox::gc_stale_outbox_rows(&pool).await.unwrap();
    for write in [
        "UPDATE message_outbox SET status = 'failed' WHERE id = $1",
        "UPDATE message_outbox SET status = 'pending', transport_state = NULL WHERE id = $1",
        "UPDATE message_outbox SET dedupe_key = NULL WHERE id = $1",
        "DELETE FROM message_outbox WHERE id = $1",
    ] {
        let changed = sqlx::query(write).bind(row).execute(&pool).await.unwrap();
        assert_eq!(changed.rows_affected(), 0, "{write}");
    }
    assert_eq!(state(&pool, row).await, held("unknown"));
    let target = "agent:boot-agent";
    let session = "unknown";
    let again = message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        &pool,
        OutboxMessage {
            target,
            content: "again",
            bot: "announce",
            source: "routine-runtime",
            reason_code: Some(INCIDENT),
            session_key: Some(session),
        },
    )
    .await
    .unwrap();
    assert_eq!(again, row);

    // An ack that cannot be stored leaves `posting`; the abandoned sweep closes it as unknown.
    let lost = incident(&pool, "lost-ack").await;
    let ack = r#"{"ok":true,"message_id":"1700"}"#;
    assert_eq!(drain(&pool, "200 OK", ack, true).await, posting());
    assert_eq!(state(&pool, lost).await, held("posting"));
    assert_eq!(drain(&pool, "200 OK", ack, false).await, []);
    assert_eq!(
        routine_incident::close_abandoned_posting(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(state(&pool, lost).await, held("unknown"));
    // Only the worker holding the lease may still confirm it; any other claim cannot.
    let (claim_owner, claimed_at): (String, chrono::DateTime<Utc>) =
        sqlx::query_as("SELECT claim_owner, claimed_at FROM message_outbox WHERE id = $1")
            .bind(lost)
            .fetch_one(&pool)
            .await
            .unwrap();
    let lease = |claim_owner| routine_incident::Lease {
        id: lost,
        claim_owner,
        claimed_at,
    };
    assert!(
        !routine_incident::ack(&pool, lease("other"), "1701")
            .await
            .unwrap()
    );
    assert!(
        routine_incident::ack(&pool, lease(&claim_owner), "1700")
            .await
            .unwrap()
    );
    assert_eq!(
        state(&pool, lost).await,
        ("sent".into(), Some("acked".into()), Some("1700".into()))
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_refusal_before_the_post_retries_the_same_incident_row_pg() {
    let (db, pool) = setup().await;
    let row = incident(&pool, "refused").await;
    assert_eq!(
        drain(&pool, "409 Conflict", "withheld", false).await,
        posting()
    );
    let (status, transport, retries): (String, Option<String>, i64) = sqlx::query_as(
        "SELECT status, transport_state, retry_count FROM message_outbox WHERE id = $1",
    )
    .bind(row)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((status.as_str(), transport, retries), ("pending", None, 1));
    sqlx::query("UPDATE message_outbox SET next_attempt_at = NULL WHERE id = $1")
        .bind(row)
        .execute(&pool)
        .await
        .unwrap();
    let ack = r#"{"ok":true,"message_id":"1800"}"#;
    assert_eq!(drain(&pool, "200 OK", ack, false).await, posting());
    assert_eq!(
        state(&pool, row).await,
        ("sent".into(), Some("acked".into()), Some("1800".into()))
    );

    pool.close().await;
    db.drop().await;
}

async fn claim(pool: &PgPool, id: i64) -> (String, chrono::DateTime<Utc>) {
    sqlx::query_as("SELECT claim_owner, claimed_at FROM message_outbox WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn a_lost_lease_never_posts_and_only_an_aged_posting_row_is_swept_pg() {
    let (db, pool) = setup().await;
    let row = incident(&pool, "lease").await;
    // Another worker reclaimed the row; the first worker still holds its old lease.
    sqlx::query(
        "UPDATE message_outbox SET status = 'processing', claim_owner = 'other', claimed_at = NOW()
         WHERE id = $1",
    )
    .bind(row)
    .execute(&pool)
    .await
    .unwrap();
    let (_, claimed_at) = claim(&pool, row).await;
    let stale = super::super::PendingMessageOutboxRow {
        id: row,
        target: "agent:boot-agent".into(),
        content: "incident".into(),
        bot: "announce".into(),
        source: "routine-runtime".into(),
        reason_code: Some(INCIDENT.into()),
        session_key: None,
        retry_count: 0,
        attachment: Ok(None),
        claim_owner: "stale".into(),
        claimed_at: claimed_at - Duration::hours(1),
    };
    let sends = Arc::new(Mutex::new(0));
    let sent = sends.clone();
    super::routine_incident::deliver(&pool, &stale, || async move {
        *sent.lock().unwrap() += 1;
        ("200 OK".to_string(), r#"{"message_id":"1900"}"#.to_string())
    })
    .await;
    assert_eq!(*sends.lock().unwrap(), 0);
    assert_eq!(state(&pool, row).await, ("processing".into(), None, None));

    // The live lease posts; the sweep leaves a post that is still within its window.
    let lease = routine_incident::Lease {
        id: row,
        claim_owner: "other",
        claimed_at,
    };
    assert!(routine_incident::begin_posting(&pool, lease).await.unwrap());
    let swept = || async {
        routine_incident::close_abandoned_posting(&pool)
            .await
            .unwrap()
    };
    assert_eq!(swept().await, 0);
    assert_eq!(state(&pool, row).await, held("posting"));
    sqlx::query(
        "UPDATE message_outbox SET claimed_at = claimed_at - INTERVAL '11 minutes' WHERE id = $1",
    )
    .bind(row)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(swept().await, 1);
    assert_eq!(state(&pool, row).await, held("unknown"));

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_redriven_incident_keeps_its_fence_and_its_key_reserves_the_same_row_pg() {
    let (db, pool) = setup().await;
    let row = incident(&pool, "redriven").await;
    // An unresolvable target is refused before any post: the same row retries, then fails.
    assert_eq!(
        drain(&pool, "404 Not Found", "unknown target", false).await,
        posting()
    );
    let retries: i64 = sqlx::query_scalar("SELECT retry_count FROM message_outbox WHERE id = $1")
        .bind(row)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        (state(&pool, row).await, retries),
        (("pending".into(), None, None), 1)
    );
    sqlx::query("UPDATE message_outbox SET next_attempt_at = NULL WHERE id = $1")
        .bind(row)
        .execute(&pool)
        .await
        .unwrap();
    // A permission refusal fails on its first attempt and reaches the operator as a terminal failure.
    let _events = crate::services::observability::async_test_runtime_lock();
    assert_eq!(
        drain(&pool, "403 Forbidden", "not in role map", false).await,
        posting()
    );
    assert_eq!(state(&pool, row).await, ("failed".into(), None, None));
    assert!(
        crate::services::observability::events::recent(usize::MAX)
            .iter()
            .any(
                |event| event.payload["quality_event_type"] == "outbox_delivery_failed"
                    && event.payload["payload"]["reason"] == "403 Forbidden: not in role map"
                    && event.payload["payload"]["outbox_id"].as_i64() == Some(row)
            )
    );

    // An operator redrive gives the row a finite fence; its next post may have been sent.
    let ids = [row];
    crate::services::message_outbox_recovery::redrive_failed_rows(&pool, &ids, "k1", "test", false)
        .await
        .unwrap();
    let finite: bool = sqlx::query_scalar(
        "SELECT dedupe_expires_at IS NOT NULL FROM message_outbox WHERE id = $1",
    )
    .bind(row)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(finite);
    assert_eq!(
        drain(&pool, "500 Internal Server Error", "timeout", false).await,
        posting()
    );
    assert_eq!(state(&pool, row).await, held("unknown"));

    let target = "agent:boot-agent";
    let session = "redriven";
    let again = message_outbox::enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        &pool,
        OutboxMessage {
            target,
            content: "again",
            bot: "announce",
            source: "routine-runtime",
            reason_code: Some(INCIDENT),
            session_key: Some(session),
        },
    )
    .await
    .unwrap();
    assert_eq!(again, row);
    // The re-reservation made the fence permanent and reopened nothing.
    message_outbox::gc_stale_outbox_rows(&pool).await.unwrap();
    assert_eq!(state(&pool, row).await, held("unknown"));
    assert_eq!(drain(&pool, "200 OK", "{}", false).await, []);
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox WHERE session_key = $1")
            .bind(session)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 1);

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_input_lost_ack_never_reposts_and_confirmed_input_keeps_normal_gc_pg() {
    let (db, pool) = setup().await;
    let lost = input(&pool, "routine:fixture:run:lost").await;
    let ack = r#"{"ok":true,"message_id":"2001"}"#;
    assert_eq!(drain(&pool, "200 OK", ack, true).await, posting());
    assert_eq!(state(&pool, lost).await, held("posting"));
    assert_eq!(
        routine_incident::close_abandoned_posting(&pool)
            .await
            .unwrap(),
        1
    );

    let confirmed = input(&pool, "routine:fixture:run:confirmed").await;
    assert_eq!(drain(&pool, "200 OK", ack, false).await, posting());
    assert_eq!(
        state(&pool, confirmed).await,
        ("sent".into(), Some("acked".into()), Some("2001".into()))
    );
    assert_eq!(state(&pool, lost).await, held("unknown"));
    assert_eq!(
        sqlx::query("DELETE FROM message_outbox WHERE id = $1")
            .bind(confirmed)
            .execute(&pool)
            .await
            .unwrap()
            .rows_affected(),
        0
    );
    sqlx::query(
        "UPDATE message_outbox
            SET created_at = NOW() - INTERVAL '31 days'
          WHERE id = ANY($1)",
    )
    .bind([lost, confirmed].as_slice())
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        message_outbox::gc_stale_outbox_rows(&pool).await.unwrap(),
        (0, 0, 1)
    );

    sqlx::query(
        "INSERT INTO message_outbox
                (target, content, bot, source, reason_code, status, transport_state,
                 transport_message_id, created_at, dedupe_key, dedupe_expires_at)
         VALUES ('channel:6551001', 'gc fixture', 'announce', 'routine-runtime',
                 'routine_input', 'sent', 'acked', '2002', NOW() - INTERVAL '31 days',
                 'routine-input-gc-fixture', NOW() - INTERVAL '1 day')",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        message_outbox::gc_stale_outbox_rows(&pool).await.unwrap(),
        (0, 0, 1)
    );
    assert_eq!(state(&pool, lost).await, held("unknown"));
    assert_eq!(drain(&pool, "200 OK", ack, false).await, []);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn routine_input_retries_typed_before_post_503_but_never_an_attempted_503_pg() {
    use super::DeliveryAttempt;

    let (db, pool) = setup().await;
    let unavailable = input(&pool, "routine:fixture:run:unavailable").await;
    for before_post in [true, false] {
        let claimed =
            drain_message_outbox_batch_once(&pool, Some("routine-phase"), move |_| async move {
                if before_post {
                    DeliveryAttempt::BeforePost(
                        "503 Service Unavailable".into(),
                        "bot not available".into(),
                    )
                } else {
                    DeliveryAttempt::Attempted(
                        "503 Service Unavailable".into(),
                        "Discord response lost".into(),
                    )
                }
            })
            .await;
        assert_eq!(claimed, 1);
        if before_post {
            assert_eq!(
                state(&pool, unavailable).await,
                ("pending".into(), None, None)
            );
            sqlx::query("UPDATE message_outbox SET next_attempt_at = NULL WHERE id = $1")
                .bind(unavailable)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
    assert_eq!(state(&pool, unavailable).await, held("unknown"));
    assert_eq!(
        drain(&pool, "200 OK", r#"{"message_id":"1999"}"#, false).await,
        []
    );
    let invalid = input(&pool, "routine:fixture:run:invalid").await;
    drain_message_outbox_batch_once(&pool, Some("routine-phase"), |_| async {
        DeliveryAttempt::BeforePost("422 Unprocessable Entity".into(), "target rejected".into())
    })
    .await;
    assert_eq!(state(&pool, invalid).await, ("failed".into(), None, None));
    pool.close().await;
    db.drop().await;
}

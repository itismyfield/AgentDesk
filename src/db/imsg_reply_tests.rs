use super::*;
use crate::db::dispatch_test_db::DispatchPostgresTestDb;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    db: DispatchPostgresTestDb,
    pool: PgPool,
    peer: PgPool,
}

impl Fixture {
    async fn create() -> Self {
        let db = DispatchPostgresTestDb::create("imsg_reply", "imsg reply S0").await;
        let pool = db.connect_and_migrate_with_max_connections(2).await;
        let tables: (bool, bool) = sqlx::query_as(
            "SELECT to_regclass('imsg_reply_obligations') IS NOT NULL,
                    to_regclass('imsg_reply_actions') IS NOT NULL",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(tables, (true, true), "S0 migration must actually execute");
        let peer = db.connect_and_migrate().await;
        Self { db, pool, peer }
    }

    async fn close(self) {
        self.pool.close().await;
        self.peer.close().await;
        self.db.drop().await;
    }
}

#[derive(Default)]
struct FakeSender {
    starts: AtomicUsize,
    active: AtomicUsize,
    maximum: AtomicUsize,
}

impl FakeSender {
    fn start(&self) {
        self.starts.fetch_add(1, Ordering::SeqCst);
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum.fetch_max(active, Ordering::SeqCst);
    }

    fn finish(&self) {
        assert!(self.active.fetch_sub(1, Ordering::SeqCst) > 0);
    }

    fn assert(&self, starts: usize) {
        assert_eq!(self.starts.load(Ordering::SeqCst), starts);
        assert!(self.maximum.load(Ordering::SeqCst) <= 1);
        assert_eq!(self.active.load(Ordering::SeqCst), 0);
    }
}

async fn seed(pool: &PgPool, origin: &str, admission: &str, expired: bool) {
    sqlx::query(
        "INSERT INTO imsg_reply_obligations
         (origin_id,agent_id,channel_id,person_id,request_hash,opened_at,expires_at,
          admission,admission_kind,episode_key,terminal_seen_at)
         SELECT $1,'agent','channel',1,'hash',t,t+INTERVAL '24 hours',
                $2,'started','episode',NOW()
         FROM (SELECT NOW()-CASE WHEN $3 THEN INTERVAL '25 hours'
                                ELSE INTERVAL '0 hours' END AS t) AS clock",
    )
    .bind(origin)
    .bind(admission)
    .bind(expired)
    .execute(pool)
    .await
    .unwrap();
}

fn action<'a>(origin: &'a str, purpose: Purpose, key: &'a str) -> ClaimAction<'a> {
    ClaimAction {
        id: Uuid::new_v4(),
        origin_id: origin,
        purpose,
        action_key: key,
        reply_episode_key: Some("episode"),
    }
}

async fn ack(pool: &PgPool, origin: &str, id: Uuid, outcome: AckOutcome) -> bool {
    ack_action(
        pool,
        &ActionAck {
            origin_id: origin,
            id,
            receipt: matches!(outcome, AckOutcome::Sent).then(|| json!({"message_id":"receipt"})),
            outcome,
        },
    )
    .await
    .unwrap()
}

async fn raw_action(
    pool: &PgPool,
    origin: &str,
    id: Uuid,
    purpose: &str,
    key: &str,
    status: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO imsg_reply_actions (id,origin_id,purpose,action_key,status,sent_at)
         VALUES ($1,$2,$3,$4,$5,CASE WHEN $5='sent' THEN NOW() ELSE NULL END)",
    )
    .bind(id)
    .bind(origin)
    .bind(purpose)
    .bind(key)
    .bind(status)
    .execute(pool)
    .await
    .map(|_| ())
}

fn assert_sqlstate(error: sqlx::Error, code: &str) {
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some(code)
    );
}

async fn snapshot(
    pool: &PgPool,
    origin: &str,
    resolution: &str,
    active: Option<Uuid>,
    actions: &[(&str, &str)],
) {
    let state = read_obligation(pool, origin).await.unwrap().unwrap();
    assert_eq!(state.origin_id, origin);
    assert_eq!(
        (state.resolution, state.active_send_action),
        (resolution.to_string(), active)
    );
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT purpose,status FROM imsg_reply_actions WHERE origin_id=$1 ORDER BY purpose,action_key",
    )
    .bind(origin)
    .fetch_all(pool)
    .await
    .unwrap();
    let expected: Vec<_> = actions
        .iter()
        .map(|(purpose, status)| (purpose.to_string(), status.to_string()))
        .collect();
    assert_eq!(rows, expected);
}

#[tokio::test]
async fn pg_r3_fallback_sent_keeps_obligation_open_for_final() {
    let f = Fixture::create().await;
    seed(&f.pool, "r3", "admitted", false).await;
    let sender = FakeSender::default();
    let fallback = claim_action(&f.pool, &action("r3", Purpose::Fallback, "b"))
        .await
        .unwrap()
        .unwrap();
    sender.start();
    assert!(ack(&f.pool, "r3", fallback, AckOutcome::Sent).await);
    sender.finish();
    snapshot(&f.pool, "r3", "open", None, &[("fallback", "sent")]).await;
    let final_id = claim_action(&f.peer, &action("r3", Purpose::Final, "f"))
        .await
        .unwrap()
        .unwrap();
    sender.start();
    assert!(ack(&f.peer, "r3", final_id, AckOutcome::Sent).await);
    sender.finish();
    sender.assert(2);
    snapshot(
        &f.pool,
        "r3",
        "replied",
        None,
        &[("fallback", "sent"), ("final", "sent")],
    )
    .await;
    f.close().await;
}

#[tokio::test]
async fn pg_r5_stale_claim_survives_reconnect_without_resend() {
    let f = Fixture::create().await;
    seed(&f.pool, "r5", "admitted", true).await;
    let id = claim_action(&f.pool, &action("r5", Purpose::Final, "f"))
        .await
        .unwrap()
        .unwrap();
    let sender = FakeSender::default();
    sender.start();
    sender.finish();
    sqlx::query("UPDATE imsg_reply_actions SET claimed_at=NOW()-INTERVAL '2 days' WHERE id=$1")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.pool.close().await;
    let restarted = f.db.connect_and_migrate().await;
    for purpose in [Purpose::Fallback, Purpose::Expiry] {
        if claim_action(&restarted, &action("r5", purpose, "restart"))
            .await
            .unwrap()
            .is_some()
        {
            sender.start();
            sender.finish();
        }
    }
    sender.assert(1);
    snapshot(&restarted, "r5", "open", Some(id), &[("final", "claimed")]).await;
    restarted.close().await;
    f.close().await;
}

#[tokio::test]
async fn pg_r7_final_and_expiry_concurrent_claims_start_one_sender() {
    let f = Fixture::create().await;
    seed(&f.pool, "r7", "admitted", true).await;
    sqlx::query("UPDATE imsg_reply_obligations SET opened_at=NOW()-INTERVAL '24 hours',expires_at=NOW() WHERE origin_id='r7'")
        .execute(&f.pool).await.unwrap();
    let final_claim = action("r7", Purpose::Final, "f");
    let expiry_claim = action("r7", Purpose::Expiry, "e");
    let sender = FakeSender::default();
    let barrier = tokio::sync::Barrier::new(2);
    let attempt = async |pool: &PgPool, claim: &ClaimAction<'_>| {
        barrier.wait().await;
        let result = claim_action(pool, claim).await.unwrap();
        if result.is_some() {
            sender.start();
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            sender.finish();
        }
        result
    };
    let (a, b) = tokio::join!(
        attempt(&f.pool, &final_claim),
        attempt(&f.peer, &expiry_claim)
    );
    assert_eq!(usize::from(a.is_some()) + usize::from(b.is_some()), 1);
    sender.assert(1);
    let (id, name) = if let Some(id) = a {
        (id, "final")
    } else {
        (b.unwrap(), "expiry")
    };
    snapshot(&f.pool, "r7", "open", Some(id), &[(name, "claimed")]).await;
    assert!(ack(&f.pool, "r7", id, AckOutcome::Sent).await);
    snapshot(
        &f.pool,
        "r7",
        if name == "final" {
            "replied"
        } else {
            "expired"
        },
        None,
        &[(name, "sent")],
    )
    .await;
    f.close().await;
}

#[tokio::test]
async fn pg_migration_rerun_preserves_checksum_and_check_contract() {
    let f = Fixture::create().await;
    seed(&f.pool, "ddl", "admitted", false).await;
    let id = Uuid::new_v4();
    raw_action(&f.pool, "ddl", id, "progress", "p", "sent")
        .await
        .unwrap();
    let before: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version=139")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    crate::db::postgres::migrate(&f.pool).await.unwrap();
    let after: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version=139")
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(before.len(), 48);
    assert_eq!(before, after);
    let version: (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*),MAX(version) FROM _sqlx_migrations WHERE version=139 AND success",
    )
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(version, (1, 139));
    for assignment in [
        "source='discord'",
        "person_id=0",
        "origin_id=''",
        "origin_id=repeat('x',257)",
        "expires_at=opened_at",
        "admission='bad'",
        "admission_kind='bad'",
        "resolution='bad'",
    ] {
        assert_sqlstate(
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE imsg_reply_obligations SET {assignment} WHERE origin_id='ddl'"
            )))
            .execute(&f.pool)
            .await
            .unwrap_err(),
            "23514",
        );
    }
    for (purpose, status) in [("invalid", "claimed"), ("final", "invalid")] {
        assert_sqlstate(
            raw_action(&f.pool, "ddl", Uuid::new_v4(), purpose, "invalid", status)
                .await
                .unwrap_err(),
            "23514",
        );
    }
    for assignment in ["sent_at=NULL", "status='not_sent'"] {
        assert_sqlstate(
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE imsg_reply_actions SET {assignment} WHERE id=$1"
            )))
            .bind(id)
            .execute(&f.pool)
            .await
            .unwrap_err(),
            "23514",
        );
    }
    assert_sqlstate(
        sqlx::query("DELETE FROM imsg_reply_obligations WHERE origin_id='ddl'")
            .execute(&f.pool)
            .await
            .unwrap_err(),
        "23503",
    );
    snapshot(&f.pool, "ddl", "open", None, &[("progress", "sent")]).await;
    let restored = read_action(&f.pool, id).await.unwrap().unwrap();
    assert_eq!(
        (restored.origin_id.as_str(), restored.status.as_str()),
        ("ddl", "sent")
    );
    f.close().await;
}

/// An admitting obligation on channel `7`, as the S1a route reserves it.
async fn admitting(pool: &PgPool, origin: &str) {
    let identity = AdmissionIdentity {
        origin_id: origin,
        agent_id: "agent",
        channel_id: "7",
        person_id: 1,
        request_hash: "hash",
    };
    assert!(reserve_admission(pool, &identity).await.unwrap());
}

async fn admitted(pool: &PgPool, origin: &str, kind: &str) {
    let settlement = AdmissionSettlement {
        admission: "admitted",
        kind: Some(kind),
        result: &json!({}),
        delivery_confirmed: Some(true),
        turn_id: None,
    };
    assert!(settle_admission(pool, origin, &settlement).await.unwrap());
}

async fn fallback(pool: &PgPool, origin: &str, episode: &str) -> Option<Uuid> {
    let claim = ClaimAction {
        reply_episode_key: Some(episode),
        ..action(origin, Purpose::Fallback, "terminal-v1")
    };
    claim_action(pool, &claim).await.unwrap()
}

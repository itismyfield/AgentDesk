use super::*;
use crate::db::dispatch_test_db::DispatchPostgresTestDb;
use serde_json::json;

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

async fn ended(pool: &PgPool, episode: &str) {
    sqlx::query(
        "UPDATE imsg_reply_obligations SET terminal_seen_at = NOW() WHERE episode_key = $1",
    )
    .bind(episode)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn s1b_multiple_origins_share_one_episode() {
    let f = Fixture::create().await;
    for origin in ["share-a", "share-b"] {
        admitting(&f.pool, origin).await;
        assert!(
            bind_episode(&f.pool, origin, "E", Some(origin))
                .await
                .unwrap()
        );
    }
    assert!(
        !bind_episode(&f.pool, "share-a", "E-other", None)
            .await
            .unwrap()
    );
    ended(&f.pool, "E").await;
    for origin in ["share-a", "share-b"] {
        let row = read_obligation(&f.peer, origin).await.unwrap().unwrap();
        assert_eq!(row.episode_key.as_deref(), Some("E"));
        assert_eq!(row.inject_nonce.as_deref(), Some(origin));
        assert!(row.terminal_seen_at.is_some());
        admitted(&f.pool, origin, "injected").await;
    }
    f.close().await;
}

#[tokio::test]
async fn pg_s1b_handback_requires_the_bound_episode_and_nonce() {
    let f = Fixture::create().await;
    admitting(&f.pool, "handed").await;
    assert!(
        bind_episode(&f.pool, "handed", "E0", Some("n0"))
            .await
            .unwrap()
    );
    ended(&f.pool, "E0").await;
    assert!(!release_episode(&f.pool, "handed", "E0").await.unwrap());
    for (episode, nonce) in [("E0", "other"), ("E-other", "n0")] {
        let handed = hand_back_busy(&f.pool, "handed", (episode, nonce), "9").await;
        assert!(!handed.unwrap(), "{episode} {nonce}");
    }
    assert!(
        hand_back_busy(&f.pool, "handed", ("E0", "n0"), "9")
            .await
            .unwrap()
    );
    let row = read_obligation(&f.peer, "handed").await.unwrap().unwrap();
    assert_eq!(
        (
            row.episode_key,
            row.queued_message_id.as_deref(),
            row.terminal_seen_at
        ),
        (None, Some("9"), None)
    );
    assert_eq!(row.inject_nonce.as_deref(), Some("n0"));
    f.close().await;
}

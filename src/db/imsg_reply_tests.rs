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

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

#[tokio::test]
async fn imessage_channel_busy_retry_and_restart_pg() {
    let f = Fixture::create().await;
    let input = |id: &str, busy| {
        json!({"channel":true,"person":7,"origin":id,"agent":"fixture",
        "channel_id":"31","message":id,"hash":"test","busy":busy,"turn":id})
    };
    let a = input("a", true);
    let (left, right) = tokio::join!(channel::confirm(&f.pool, &a), channel::confirm(&f.peer, &a));
    left.unwrap();
    right.unwrap();
    channel::confirm(&f.peer, &input("b", true)).await.unwrap();
    channel::confirm(&f.pool, &input("c", false)).await.unwrap();
    let notice = channel::next_send(&f.pool).await.unwrap().unwrap();
    assert_eq!(notice["body"], "하던 일이 끝나면 답할게요");
    let retry = channel::next_send(&f.peer).await.unwrap().unwrap();
    assert_eq!(retry, notice);
    channel::answer(&f.pool, "a", "response").await.unwrap();
    channel::answer(&f.peer, "a", "response").await.unwrap();
    let mut messages = Vec::new();
    for _ in 0..2 {
        let message = channel::next_send(&f.peer).await.unwrap().unwrap();
        channel::sent(
            &f.pool,
            serde_json::from_value(message["id"].clone()).unwrap(),
        )
        .await
        .unwrap();
        messages.push(message["body"].clone());
    }
    assert!(messages.contains(&json!("response")));
    assert!(messages.contains(&notice["body"]));
    assert!(channel::next_send(&f.pool).await.unwrap().is_none());
    channel::confirm(&f.pool, &input("d", true)).await.unwrap();
    assert_eq!(
        channel::next_send(&f.peer).await.unwrap().unwrap()["body"],
        notice["body"]
    );
    f.close().await;
}

#[tokio::test]
async fn imessage_new_busy_notice_after_unconfirmed_answer_pg() {
    let f = Fixture::create().await;
    let input = |id: &str| {
        json!({"channel":true,"person":7,"origin":id,"agent":"fixture",
        "channel_id":"31","message":id,"hash":"test","busy":true,"turn":id})
    };
    channel::confirm(&f.pool, &input("a")).await.unwrap();
    let notice = channel::next_send(&f.pool).await.unwrap().unwrap();
    channel::sent(
        &f.pool,
        serde_json::from_value(notice["id"].clone()).unwrap(),
    )
    .await
    .unwrap();
    channel::answer(&f.pool, "a", "response").await.unwrap();
    assert_eq!(
        channel::next_send(&f.pool).await.unwrap().unwrap()["body"],
        "response"
    );
    channel::confirm(&f.peer, &input("b")).await.unwrap();
    let mut seen = false;
    for _ in 0..2 {
        let retry = channel::next_send(&f.peer).await.unwrap().unwrap();
        seen |= retry["body"] == notice["body"] && retry["id"] != notice["id"];
    }
    assert!(seen);
    f.close().await;
}

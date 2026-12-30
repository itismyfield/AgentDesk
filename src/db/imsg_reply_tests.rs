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

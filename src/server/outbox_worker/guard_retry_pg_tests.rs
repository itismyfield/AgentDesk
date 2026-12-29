use super::*;
use crate::services::message_outbox::{self, OutboxMessage};

#[tokio::test]
async fn remote_mailbox_held_progress_releases_the_final_reply_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut tx = pool.begin().await.unwrap();
    for (reason, content, key) in [
        ("remote_agent.progress", "step", "remote-request:r1:a"),
        ("remote_agent.reply", "answer", "remote-request:r1:b"),
    ] {
        message_outbox::enqueue_outbox_pg_on_tx_with_ttl(
            &mut tx,
            OutboxMessage {
                target: "channel:20",
                content,
                bot: "30",
                source: "system",
                reason_code: Some(reason),
                session_key: Some(key),
            },
            0,
        )
        .await
        .unwrap()
        .unwrap();
    }
    tx.commit().await.unwrap();
    let registry = crate::services::chat::outbound::registry::new_registry();
    let mut sent = Vec::new();
    for _ in 0..2 {
        drain_message_outbox_batch_once(&pool, None, |row| {
            let (pool, registry) = (&pool, &registry);
            if row.content == "answer" {
                sent.push(row.content.clone());
            }
            async move {
                if row.content == "step" {
                    outbox_actionable_delivery::deliver(registry, pool, &row).await
                } else {
                    ("200 OK".to_owned(), String::new()).into()
                }
            }
        })
        .await;
    }
    let error: String = sqlx::query_scalar("SELECT error FROM message_outbox WHERE content='step'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(sent, ["answer"], "{error}");
    assert!(
        error.starts_with("422 ") && error.contains("owner"),
        "{error}"
    );
    pool.close().await;
    db.drop().await;
}

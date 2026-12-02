use super::write::{self, CanonicalInput};
use crate::db::auto_queue::test_support::TestPostgresDb;
use sqlx::PgPool;

fn input(key: &str) -> CanonicalInput {
    CanonicalInput {
        request_key: key.into(),
        provider: "claude".into(),
        channel: "chan".into(),
        sources: vec!["s1".into(), "s2".into()],
        original_text: format!("original request {key}"),
        owner_id: "user".into(),
        agent_id: "agent".into(),
        attachments: serde_json::json!([{ "id": "attachment-1" }]),
        reply_context: Some("reply context".into()),
        provenance: "new_input",
    }
}

async fn rows(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM intake_outbox WHERE replay_disposition IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap()
}

// Concurrent registrations of one key all reuse the first receipt; none is fenced or duplicated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_key_registrations_serialise_and_reuse_one_receipt_pg() {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(16).await;
    for round in 0..8 {
        let key = format!("race-{round}");
        let racers = (0..8).map(|n| {
            let (pool, request) = (pool.clone(), input(&key));
            tokio::spawn(async move {
                write::register_or_reuse(&pool, &request, &format!("node-{n}")).await
            })
        });
        let mut ids = Vec::new();
        for racer in racers.collect::<Vec<_>>() {
            let outcome = racer.await.unwrap();
            ids.push(
                outcome
                    .unwrap_or_else(|error| panic!("{key}: {error:?}"))
                    .id,
            );
        }
        ids.dedup();
        assert_eq!(ids.len(), 1, "{key}: {ids:?}");
    }
    assert_eq!(rows(&pool).await, 8);
    pool.close().await;
    fixture.drop().await;
}

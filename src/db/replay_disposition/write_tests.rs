use super::receipt::Disposition;
use super::write::{self, CanonicalInput, WriteError};
use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::PgPool;

async fn setup() -> (TestPostgresDb, PgPool) {
    let fixture = TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate_with_max_connections(4).await;
    (fixture, pool)
}

async fn finish(fixture: TestPostgresDb, pool: PgPool) {
    pool.close().await;
    fixture.drop().await;
}

fn input(key: &str, channel: &str, sources: &[&str]) -> CanonicalInput {
    CanonicalInput {
        request_key: key.into(),
        provider: "claude".into(),
        channel: channel.into(),
        sources: sources.iter().map(|source| source.to_string()).collect(),
        original_text: format!("original request {key}"),
        owner_id: "user".into(),
        agent_id: "agent".into(),
        attachments: serde_json::json!([{ "id": "attachment-1" }]),
        reply_context: Some("reply context".into()),
        provenance: "new_input",
    }
}

async fn register(pool: &PgPool, request: &CanonicalInput) -> i64 {
    let receipt = write::register_or_reuse(pool, request, "node-a")
        .await
        .expect("register receipt");
    assert_eq!(receipt.disposition, Disposition::RegisteredNotStarted);
    receipt.id
}

async fn start(pool: &PgPool, request: &CanonicalInput) -> i64 {
    let id = register(pool, request).await;
    sqlx::query(
        "UPDATE intake_outbox
            SET replay_disposition = 'started_unclassified',
                replay_owner_incarnation = 'incarnation-a',
                replay_preserved = replay_preserved || jsonb_build_object(
                    'projection', jsonb_build_object('nonce', replay_episode_nonce))
          WHERE id = $1",
    )
    .bind(id)
    .execute(pool)
    .await
    .expect("start registered attempt");
    id
}

fn fenced(result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>, operation: &str) {
    let error = result.expect_err(operation);
    let constraint = error.as_database_error().and_then(|db| db.constraint());
    assert_eq!(
        constraint,
        Some("replay_disposition_fence"),
        "{operation}: {error}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_source_of_a_started_request_is_not_registered_again_pg() {
    let (fixture, pool) = setup().await;
    start(&pool, &input("started-elsewhere", "chan", &["m9"])).await;
    let overlapping = input("overlapping", "chan", &["m3", "m9"]);
    assert!(matches!(
        write::register_or_reuse(&pool, &overlapping, "node-a").await,
        Err(WriteError::Fenced(message)) if message.contains("already started")
    ));
    finish(fixture, pool).await;
}

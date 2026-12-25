use crate::db::dispatched_sessions::{
    DispatchedSessionSnapshot, SessionListingMode, list_dispatched_session_snapshots_pg,
};
use crate::db::test_postgres_db::TestPostgresDb;
use sqlx::{FromRow, PgPool};

async fn setup() -> (TestPostgresDb, PgPool) {
    let database = TestPostgresDb::create().await;
    let pool = database.connect_and_migrate_with_max_connections(12).await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('retry-agent', 'Retry Agent', 'codex', 'retry-channel')
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&pool)
    .await
    .expect("seed retry agent");
    (database, pool)
}

async fn finish(database: TestPostgresDb, pool: PgPool) {
    pool.close().await;
    database.drop().await;
}

#[tokio::test]
async fn session_listing_from_row_preserves_modes_and_joins_pg() {
    let (database, pool) = setup().await;
    sqlx::query(
        "INSERT INTO sessions (id, session_key, agent_id, status, tokens)
         VALUES (30, 'running', 'retry-agent', 'turn_active', 42),
                (10, 'stopped', 'retry-agent', 'disconnected', 0),
                (40, 'aborted', NULL, 'aborted', 0),
                (20, 'idle', NULL, 'idle', 0)",
    )
    .execute(&pool)
    .await
    .expect("seed listing sessions");

    let ids = |rows: &[DispatchedSessionSnapshot]| rows.iter().map(|s| s.id).collect::<Vec<_>>();
    let working = list_dispatched_session_snapshots_pg(&pool, SessionListingMode::Working)
        .await
        .expect("list working sessions");
    assert_eq!(ids(&working), [20, 30]);
    assert_eq!(working[1].tokens, 42);

    let merged = list_dispatched_session_snapshots_pg(&pool, SessionListingMode::IncludeMerged)
        .await
        .expect("list all sessions");
    assert_eq!(ids(&merged), [10, 20, 30, 40]);
    let live = list_dispatched_session_snapshots_pg(&pool, SessionListingMode::Live)
        .await
        .expect("list live sessions");
    assert_eq!(ids(&live), [20, 30]);
    let idle = &live[0];
    assert_eq!(idle.session_key.as_deref(), Some("idle"));
    assert_eq!(idle.sprite_number, None);
    assert_eq!(idle.avatar_emoji, None);

    let invalid = sqlx::query(
        "INSERT INTO sessions (id, session_key, tokens) VALUES (50, 'invalid', NULL) RETURNING *",
    )
    .fetch_one(&pool)
    .await
    .expect("seed null token count");
    let error = DispatchedSessionSnapshot::from_row(&invalid).expect_err("tokens must be decoded");
    assert_eq!(
        list_dispatched_session_snapshots_pg(&pool, SessionListingMode::IncludeMerged)
            .await
            .expect_err("reject invalid session"),
        format!("decode postgres tokens for session 50: {error}")
    );
    finish(database, pool).await;
}

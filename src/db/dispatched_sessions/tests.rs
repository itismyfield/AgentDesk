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

async fn seed_origin(pool: &PgPool, suffix: &str) -> (String, String) {
    let card_id = format!("retry-card-{suffix}");
    let dispatch_id = format!("retry-origin-{suffix}");
    sqlx::query(
        "INSERT INTO kanban_cards (id, title, status, assigned_agent_id)
         VALUES ($1, $1, 'in_progress', 'retry-agent')",
    )
    .bind(&card_id)
    .execute(pool)
    .await
    .expect("seed retry card");
    sqlx::query(
        "INSERT INTO task_dispatches
            (id, kanban_card_id, to_agent_id, dispatch_type, status, title, context, retry_count)
         VALUES ($1, $2, 'retry-agent', 'implementation', 'dispatched', $1, '{}', 2)",
    )
    .bind(&dispatch_id)
    .bind(&card_id)
    .execute(pool)
    .await
    .expect("seed origin dispatch");
    (card_id, dispatch_id)
}

#[tokio::test]
async fn session_listing_from_row_preserves_modes_and_joins_pg() {
    let (database, pool) = setup().await;
    let (_, dispatch) = seed_origin(&pool, "listing").await;
    let (_, stopped) = seed_origin(&pool, "stopped").await;
    sqlx::query(
        "INSERT INTO sessions (id, session_key, agent_id, status, active_dispatch_id, tokens)
         VALUES (30, 'running', 'retry-agent', 'turn_active', $1, 42),
                (10, 'stopped', 'retry-agent', 'disconnected', $2, 0),
                (40, 'aborted', NULL, 'aborted', NULL, 0),
                (20, 'idle', NULL, 'idle', NULL, 0)",
    )
    .bind(&dispatch)
    .bind(&stopped)
    .execute(&pool)
    .await
    .expect("seed listing sessions");

    let ids = |rows: &[DispatchedSessionSnapshot]| rows.iter().map(|s| s.id).collect::<Vec<_>>();
    let dispatched = list_dispatched_session_snapshots_pg(&pool, SessionListingMode::Dispatched)
        .await
        .expect("list dispatched sessions");
    assert_eq!(ids(&dispatched), [10, 30]);
    let running = &dispatched[1];
    assert_eq!(running.tokens, 42);
    assert_eq!(running.active_dispatch_id.as_ref(), Some(&dispatch));
    assert_eq!(running.dispatch_type.as_deref(), Some("implementation"));
    assert_eq!(running.dispatch_row_status.as_deref(), Some("dispatched"));
    assert!(running.dispatch_created_at.is_some());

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
    assert_eq!(idle.dispatch_row_status, None);
    assert_eq!(idle.dispatch_created_at, None);
    assert_eq!(idle.dispatch_sent_at, None);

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

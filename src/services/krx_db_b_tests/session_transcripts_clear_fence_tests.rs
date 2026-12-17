use crate::db::session_transcripts::capture_channel_clear_fence_for_test as capture_channel_clear_fence;
use crate::db::session_transcripts::clear_fence_pg_tests::{
    CLEARED, channel_pairs, create_pool, entry,
};
use crate::db::session_transcripts::*;
#[tokio::test]
async fn sa2_own_clear_and_midturn_clear_pg() {
    for response in ["오늘 브리핑입니다", "NO_REPLY"] {
        let (db, pool) = create_pool().await;
        record_recent_context_boundary(Some(&pool), "200", &CLEARED)
            .await
            .expect("own clear");
        let fence = capture_channel_clear_fence(Some(&pool), "200").await;
        let mut item = entry("discord:200:9001", "200", 0); // Synthetic snowflake predates own clear.
        item.assistant_message = response;
        assert!(
            persist_turn_db_with_clear_fence_for_test(Some(&pool), item, Some(fence.clone()))
                .await
                .expect("own insert")
        );
        assert_eq!(channel_pairs(&pool, "200").await.len(), 1);
        record_recent_context_boundary(Some(&pool), "200", &CLEARED)
            .await
            .expect("midturn clear");
        assert!(
            !persist_turn_db_with_clear_fence_for_test(
                Some(&pool),
                entry("stale", "200", i64::MAX),
                Some(fence)
            )
            .await
            .expect("stale insert")
        );
        let (pairs, pending) = fetch_recent_channel_prompt_context(&pool, "200", 10)
            .await
            .expect("read midturn boundary");
        assert_eq!(
            pending.map(|b| b.kind),
            Some(RecentContextBoundaryKind::Cleared)
        );
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].assistant_message, response);
        pool.close().await;
        db.drop().await;
    }
}

async fn mark(pool: &sqlx::PgPool, run: &str, channel: &str, thread: Option<&str>) {
    sqlx::query("UPDATE routine_runs SET turn_id = 'discord:200:9001', result_json = $2 WHERE id = $1")
        .bind(run)
        .bind(serde_json::json!({"channel_id": channel, "discord_thread_id": thread}))
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn sa2_exact_routine_attempt_proof_pg() {
    let (db, pool) = create_pool().await;
    sqlx::query(
        "INSERT INTO routines (id, script_ref, name, in_flight_run_id) VALUES ('routine', 'fixture', 'fixture', 'run')",
    )
    .execute(pool)
    .await
    .expect("routine");
    sqlx::query("INSERT INTO routine_runs (id, routine_id) VALUES ('run', 'routine'), ('duplicate', 'routine')").execute(pool).await.expect("runs");
    for (channel, thread, expected) in [
        ("200", Some("200"), true),
        ("200", None, true),
        ("parent", None, false),
        ("parent", Some("200"), false),
        ("200", Some("sibling"), false),
    ] {
        mark(&pool, "run", channel, thread).await;
        assert_eq!(
            routine_attempt_owns_turn_pg(Some(&pool), "discord:200:9001", "200").await,
            expected
        );
    }
    assert!(!routine_attempt_owns_turn_pg(Some(&pool), "foreign", "200").await);
    assert!(!routine_attempt_owns_turn_pg(None, "discord:200:9001", "200").await);
    for run in ["run", "duplicate"] {
        mark(&pool, run, "200", Some("200")).await;
    }
    assert!(!routine_attempt_owns_turn_pg(Some(&pool), "discord:200:9001", "200").await);
    sqlx::query("ALTER TABLE routine_runs RENAME TO hidden_runs")
        .execute(&pool)
        .await
        .expect("hide proof");
    assert!(!routine_attempt_owns_turn_pg(Some(&pool), "discord:200:9001", "200").await);
    pool.close().await;
    db.drop().await;
}

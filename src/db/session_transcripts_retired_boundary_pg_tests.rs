use super::*;

const CHANNEL: &str = "retired-boundary";

pub(super) async fn advance_legacy_boundary(
    mut tx: Transaction<'_, Postgres>,
    channel_id: &str,
) -> Result<()> {
    lock_channel_transcript_clear_fence(&mut tx, channel_id).await?;
    let result = sqlx::query(
        "UPDATE channel_session_clear_boundaries
         SET cleared_at = NOW(), clear_generation = clear_generation + 1,
             cleared_through_id = (SELECT MAX(id) FROM session_transcripts WHERE channel_id = $1)
         WHERE channel_id = $1",
    )
    .bind(channel_id)
    .execute(&mut *tx)
    .await?;
    assert_eq!(result.rows_affected(), 1);
    tx.commit().await?;
    Ok(())
}

async fn snapshot(
    pool: &PgPool,
) -> Result<(
    Vec<ChannelTranscriptPair>,
    Option<RecentContextBoundaryKind>,
    ChannelClearFence,
)> {
    let (pairs, boundary) = fetch_recent_channel_prompt_context(pool, CHANNEL, 10).await?;
    let fence = capture_channel_clear_fence(Some(pool), CHANNEL).await;
    assert!(fence.generation > 0, "boundary observation must succeed");
    Ok((pairs, boundary.map(|b| b.kind), fence))
}

type NativeMarker = (
    Option<i64>,
    Option<serde_json::Value>,
    Option<chrono::DateTime<chrono::Utc>>,
);

async fn native_marker(pool: &PgPool) -> Result<NativeMarker> {
    Ok(sqlx::query_as("SELECT native_clear_generation, native_clear_ticket, native_clear_resolved_at FROM channel_session_clear_boundaries WHERE channel_id = $1")
        .bind(CHANNEL).fetch_one(pool).await?)
}

fn entry(turn_id: &str) -> PersistSessionTranscript<'_> {
    PersistSessionTranscript {
        turn_id,
        session_key: Some("retired-clear-session"),
        channel_id: Some(CHANNEL),
        agent_id: None,
        provider: Some("claude"),
        user_message: "fresh input",
        assistant_message: "fresh answer",
        events: &[],
        duration_ms: None,
        turn_started_at_millis: Some(i64::MAX),
    }
}

#[tokio::test]
async fn clear_prompt_context_survives_upgrade_and_expires_at_the_next_legacy_clear_pg()
-> Result<()> {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_clear_context_upgrade",
        "older and newer channel clear writers",
    )
    .await;
    let pool = db.connect_and_migrate().await;
    let prior = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: Some(PreviousProviderSession {
            provider: "claude".into(),
            session_id: "session-before-clear".into(),
            path: None,
        }),
    };
    let cleared_turn = PersistSessionTranscript {
        user_message: "before clear",
        ..entry("before-clear")
    };
    assert!(persist_turn_db(Some(&pool), cleared_turn).await?);
    let mut tx = begin_channel_clear_boundary_tx(&pool).await?;
    lock_channel_transcript_clear_fence(&mut tx, CHANNEL).await?;
    sqlx::query(
        "INSERT INTO channel_session_clear_boundaries
             (channel_id, cleared_at, cleared_through_id, clear_generation, recent_context)
         SELECT $1, NOW(), COALESCE(MAX(id), 0), 1, $2
         FROM session_transcripts WHERE channel_id = $1",
    )
    .bind(CHANNEL)
    .bind(sqlx::types::Json(&prior))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let fresh = RecentContextBoundary {
        kind: RecentContextBoundaryKind::ContextSevered,
        previous_session: None,
    };
    for repeat in [false, true] {
        if repeat {
            record_recent_context_boundary(Some(&pool), CHANNEL, &fresh).await?;
        }
        let (pairs, boundary) = fetch_recent_channel_prompt_context(&pool, CHANNEL, 3).await?;
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].user_message, "before clear");
        assert_eq!(
            boundary.unwrap().previous_session.unwrap().session_id,
            "session-before-clear"
        );
    }
    let fence = capture_channel_clear_fence(Some(&pool), CHANNEL).await;
    assert!(
        persist_turn_db_with_clear_fence(Some(&pool), entry("after-clear"), Some(fence)).await?
    );
    let (pairs, boundary) = fetch_recent_channel_prompt_context(&pool, CHANNEL, 3).await?;
    assert!(boundary.is_none());
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].user_message, "fresh input");

    advance_legacy_boundary(begin_channel_clear_boundary_tx(&pool).await?, CHANNEL).await?;
    let (pairs, boundary) = fetch_recent_channel_prompt_context(&pool, CHANNEL, 3).await?;
    assert!(pairs.is_empty() && boundary.is_none());
    record_recent_context_boundary(Some(&pool), CHANNEL, &fresh).await?;
    let (_, boundary) = fetch_recent_channel_prompt_context(&pool, CHANNEL, 3).await?;
    assert!(boundary.unwrap().previous_session.is_none());
    pool.close().await;
    db.drop().await;
    Ok(())
}

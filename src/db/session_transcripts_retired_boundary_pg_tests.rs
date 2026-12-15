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

async fn set_native_marker(pool: &PgPool, present: bool) -> Result<()> {
    sqlx::query("UPDATE channel_session_clear_boundaries SET native_clear_generation = CASE WHEN $2 THEN 1 END, native_clear_ticket = CASE WHEN $2 THEN '{}'::jsonb END, native_clear_resolved_at = NULL WHERE channel_id = $1")
        .bind(CHANNEL).bind(present).execute(pool).await?;
    Ok(())
}

fn entry(turn_id: &str) -> PersistSessionTranscript<'_> {
    PersistSessionTranscript {
        turn_id,
        session_key: Some("retired-clear-session"),
        channel_id: Some(CHANNEL),
        agent_id: None,
        provider: Some("claude"),
        dispatch_id: None,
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
    // The first version of the context writer stored the JSON without a generation tag.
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
    // The new process can pick up the pending reference even on a second boundary.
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

    // The pre-migration writer advances the fence while leaving the previous JSON in place.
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

#[tokio::test]
async fn unresolved_retired_marker_preserves_general_clear_readers_and_turn_fences_pg() -> Result<()>
{
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_retired_clear_boundary",
        "retired clear compatibility",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    sqlx::query("INSERT INTO channel_session_clear_boundaries (channel_id, cleared_at, cleared_through_id, clear_generation) VALUES ($1, '2026-01-01 00:00:00+00', 0, 1)")
        .bind(CHANNEL).execute(&pool).await?;
    for (turn, created_at) in [
        ("before", "2025-12-31T23:59:59Z"),
        ("equal", "2026-01-01T00:00:00Z"),
        ("after", "2026-01-01T00:00:01Z"),
    ] {
        sqlx::query("INSERT INTO session_transcripts (turn_id, channel_id, user_message, assistant_message, created_at) VALUES ($1, $2, $1, 'answer', $3)")
            .bind(turn).bind(CHANNEL)
            .bind(chrono::DateTime::parse_from_rfc3339(created_at)?).execute(&pool).await?;
    }
    let legacy = snapshot(&pool).await?;
    assert_eq!(
        legacy.0,
        vec![ChannelTranscriptPair {
            user_message: "after".into(),
            assistant_message: "answer".into()
        }]
    );
    assert!(legacy.1.is_none());
    set_native_marker(&pool, true).await?;
    let marker = native_marker(&pool).await?;
    assert_eq!(marker, (Some(1), Some(serde_json::json!({})), None));
    assert_eq!(
        snapshot(&pool).await?,
        legacy,
        "native marker must not affect general readers or intake fence"
    );
    assert!(
        persist_turn_db_with_clear_fence(Some(&pool), entry("admitted"), Some(legacy.2.clone()))
            .await?,
        "unresolved marker must not block an admitted turn"
    );

    for (generation, kind, expected_pairs) in [
        (2, RecentContextBoundaryKind::Cleared, 4),
        (3, RecentContextBoundaryKind::ContextSevered, 5),
    ] {
        let boundary = RecentContextBoundary {
            kind,
            previous_session: None,
        };
        record_recent_context_boundary(Some(&pool), CHANNEL, &boundary).await?;
        assert_eq!(
            native_marker(&pool).await?,
            marker,
            "ordinary clear must preserve retired columns"
        );
        let native = snapshot(&pool).await?;
        assert_eq!(native.1, Some(kind));
        assert_eq!(native.2.generation, generation);
        assert_eq!(native.0.len(), expected_pairs);
        set_native_marker(&pool, false).await?;
        assert_eq!(
            snapshot(&pool).await?,
            native,
            "native and legacy boundary decisions must match"
        );
        set_native_marker(&pool, true).await?;
        assert!(
            !persist_turn_db_with_clear_fence(Some(&pool), entry("stale"), Some(legacy.2.clone()))
                .await?,
            "ordinary clear must still fence an earlier turn"
        );
        assert!(
            persist_turn_db_with_clear_fence(
                Some(&pool),
                entry(&format!("fresh-{generation}")),
                Some(native.2)
            )
            .await?,
            "fresh input must pass with an unresolved retired marker"
        );
        let (pairs, pending) = fetch_recent_channel_prompt_context(&pool, CHANNEL, 10).await?;
        assert!(pending.is_none());
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].user_message, "fresh input");
    }
    pool.close().await;
    db.drop().await;
    Ok(())
}

async fn dispatch_has_assistant_response_pg(pool: &PgPool, dispatch_id: &str) -> Result<bool> {
    sqlx::query_scalar::<_, bool>(
        "SELECT COUNT(*) > 0
         FROM session_transcripts
         WHERE dispatch_id = $1
           AND BTRIM(assistant_message) <> ''",
    )
    .bind(dispatch_id)
    .fetch_one(pool)
    .await
    .map_err(|e| anyhow!("session transcript lookup failed: {e}"))
}

#[tokio::test]
async fn session_transcript_dispatch_lookup_index_pg() -> Result<()> {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "transcript_dispatch_lookup",
        "session transcript dispatch lookup",
    )
    .await;
    let pool = db.connect_and_migrate().await;

    let has_lookup_index: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM pg_index i
            JOIN pg_class c ON c.oid = i.indexrelid
            JOIN pg_am am ON am.oid = c.relam
            JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0]
            WHERE i.indrelid = 'public.session_transcripts'::regclass
              AND i.indisvalid AND i.indpred IS NULL
              AND am.amname = 'btree' AND a.attname = 'dispatch_id'
        )",
    )
    .fetch_one(&pool)
    .await?;
    assert!(
        has_lookup_index,
        "session_transcripts needs a valid B-tree index with dispatch_id as its first key"
    );

    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, dispatch_id, assistant_message)
         VALUES ('blank-turn', 'blank-dispatch', '   '),
                ('answered-turn', 'answered-dispatch', 'answer')",
    )
    .execute(&pool)
    .await?;
    assert!(!dispatch_has_assistant_response_pg(&pool, "blank-dispatch").await?);
    assert!(dispatch_has_assistant_response_pg(&pool, "answered-dispatch").await?);

    pool.close().await;
    db.drop().await;
    Ok(())
}

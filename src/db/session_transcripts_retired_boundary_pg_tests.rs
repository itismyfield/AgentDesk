use super::*;

const CHANNEL: &str = "retired-boundary";

async fn snapshot(
    pool: &PgPool,
) -> Result<(
    Vec<ChannelTranscriptPair>,
    i64,
    Vec<ChannelTranscriptPair>,
    ChannelClearFence,
)> {
    let recent = fetch_recent_channel_pairs(pool, CHANNEL, 10).await?;
    let mut tx = pool.begin().await?;
    let frontier = fetch_channel_frontier_tx(&mut tx, CHANNEL).await?;
    let bounded = fetch_channel_pairs_up_to_frontier_tx(&mut tx, CHANNEL, frontier, 10).await?;
    tx.commit().await?;
    let fence = capture_channel_clear_fence(Some(pool), CHANNEL).await;
    assert!(fence.generation > 0, "boundary observation must succeed");
    Ok((recent, frontier, bounded, fence))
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
    assert_eq!(legacy.2, legacy.0);
    set_native_marker(&pool, true).await?;
    let marker = native_marker(&pool).await?;
    assert_eq!(marker, (Some(1), Some(serde_json::json!({})), None));
    assert_eq!(
        snapshot(&pool).await?,
        legacy,
        "native marker must not affect general readers or intake fence"
    );
    assert!(
        persist_turn_db_with_clear_fence(Some(&pool), entry("admitted"), Some(legacy.3.clone()))
            .await?,
        "unresolved marker must not block an admitted turn"
    );

    for transactional in [true, false] {
        if transactional {
            let tx = begin_channel_clear_boundary_tx(&pool).await?;
            finish_channel_clear_boundary_tx(tx, CHANNEL).await?;
        } else {
            record_channel_clear_boundary(Some(&pool), CHANNEL).await?;
        }
        assert_eq!(
            native_marker(&pool).await?,
            marker,
            "ordinary clear must preserve retired columns"
        );
        let native = snapshot(&pool).await?;
        assert!(
            native.0.is_empty() && native.2.is_empty(),
            "ordinary clear must cover all committed pairs"
        );
        assert_eq!(native.3.generation, if transactional { 2 } else { 3 });
        set_native_marker(&pool, false).await?;
        assert_eq!(
            snapshot(&pool).await?,
            native,
            "native and legacy boundary decisions must match"
        );
        set_native_marker(&pool, true).await?;
        assert!(
            !persist_turn_db_with_clear_fence(Some(&pool), entry("stale"), Some(legacy.3.clone()))
                .await?,
            "ordinary clear must still fence an earlier turn"
        );
        assert!(
            persist_turn_db_with_clear_fence(
                Some(&pool),
                entry(if transactional { "fresh-2" } else { "fresh-3" }),
                Some(native.3)
            )
            .await?,
            "fresh input must pass with an unresolved retired marker"
        );
    }
    pool.close().await;
    db.drop().await;
    Ok(())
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

async fn context_boundary(pool: &PgPool, session_id: Option<&str>) -> Result<()> {
    record_recent_context_boundary(
        Some(pool),
        CHANNEL,
        &RecentContextBoundary {
            kind: RecentContextBoundaryKind::Cleared,
            previous_session: session_id.map(|id| PreviousProviderSession {
                provider: "claude".into(),
                session_id: id.into(),
                path: None,
            }),
        },
    )
    .await
}

async fn prompt_boundary_session(pool: &PgPool) -> Result<Option<String>> {
    let (_, boundary) = fetch_recent_channel_prompt_context(pool, CHANNEL, 3).await?;
    Ok(boundary.and_then(|boundary| {
        boundary
            .previous_session
            .map(|previous| previous.session_id)
    }))
}

async fn record_fresh_goal_without_selector(pool: &PgPool) -> Result<()> {
    record_recent_context_boundary(
        Some(pool),
        CHANNEL,
        &RecentContextBoundary {
            kind: RecentContextBoundaryKind::ContextSevered,
            previous_session: None,
        },
    )
    .await
}

#[tokio::test]
async fn first_untagged_clear_preserves_unconsumed_recent_context_pg() -> Result<()> {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_first_untagged_clear",
        "upgrade an unconsumed clear boundary",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    assert!(persist_turn_db(Some(&pool), entry("session-a")).await?);

    // Run the original 0210 writer, which stores context without a generation key.
    let mut tx = begin_channel_clear_boundary_tx(&pool).await?;
    lock_channel_transcript_clear_fence(&mut tx, CHANNEL).await?;
    sqlx::query(
        "INSERT INTO channel_session_clear_boundaries AS clear_boundary (
             channel_id, cleared_at, cleared_through_id, clear_generation, recent_context
         )
         SELECT $1, NOW(), COALESCE(MAX(id), 0), 1, $2
           FROM session_transcripts
          WHERE channel_id = $1
         ON CONFLICT (channel_id) DO UPDATE SET
             cleared_at = GREATEST(clear_boundary.cleared_at, EXCLUDED.cleared_at),
             cleared_through_id = GREATEST(
                 clear_boundary.cleared_through_id, EXCLUDED.cleared_through_id
             ),
             clear_generation = clear_boundary.clear_generation + 1,
             recent_context = CASE
                 WHEN EXCLUDED.recent_context IS NOT NULL
                   AND EXCLUDED.recent_context->>'previous_session' IS NULL
                   AND clear_boundary.recent_context->>'previous_session' IS NOT NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM session_transcripts AS later
                       WHERE later.channel_id = clear_boundary.channel_id AND later.channel_context
                         AND later.id > clear_boundary.cleared_through_id
                         AND later.created_at > clear_boundary.cleared_at
                   )
                 THEN jsonb_set(EXCLUDED.recent_context, '{previous_session}',
                                clear_boundary.recent_context->'previous_session')
                 ELSE EXCLUDED.recent_context
             END",
    )
    .bind(CHANNEL)
    .bind(sqlx::types::Json(RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session: Some(PreviousProviderSession {
            provider: "claude".into(),
            session_id: "session-a".into(),
            path: None,
        }),
    }))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let after_upgrade = prompt_boundary_session(&pool).await?;
    record_fresh_goal_without_selector(&pool).await?;
    let after_fresh = prompt_boundary_session(&pool).await?;

    pool.close().await;
    db.drop().await;
    assert_eq!(
        after_upgrade.as_deref(),
        Some("session-a"),
        "upgrade hid the unconsumed first clear"
    );
    assert_eq!(
        after_fresh.as_deref(),
        Some("session-a"),
        "fresh goal lost the unconsumed first clear"
    );
    Ok(())
}

#[tokio::test]
async fn legacy_clear_does_not_revive_consumed_recent_context_pg() -> Result<()> {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_legacy_clear_context",
        "mixed-version clear boundary",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    assert!(persist_turn_db(Some(&pool), entry("session-a")).await?);
    context_boundary(&pool, Some("session-a")).await?;
    assert_eq!(
        prompt_boundary_session(&pool).await?.as_deref(),
        Some("session-a")
    );
    let fence = capture_channel_clear_fence(Some(&pool), CHANNEL).await;
    assert!(persist_turn_db_with_clear_fence(Some(&pool), entry("session-b"), Some(fence)).await?);
    assert_eq!(prompt_boundary_session(&pool).await?, None);

    // Run the pre-0210 clear writer under its production channel lock.
    let mut tx = begin_channel_clear_boundary_tx(&pool).await?;
    lock_channel_transcript_clear_fence(&mut tx, CHANNEL).await?;
    sqlx::query(
        "INSERT INTO channel_session_clear_boundaries (
             channel_id, cleared_at, cleared_through_id, clear_generation
         )
         SELECT $1, NOW(), COALESCE(MAX(id), 0), 1
           FROM session_transcripts
          WHERE channel_id = $1
         ON CONFLICT (channel_id) DO UPDATE SET
             cleared_at = GREATEST(
                 channel_session_clear_boundaries.cleared_at,
                 EXCLUDED.cleared_at
             ),
             cleared_through_id = GREATEST(
                 channel_session_clear_boundaries.cleared_through_id,
                 EXCLUDED.cleared_through_id
             ),
             clear_generation = channel_session_clear_boundaries.clear_generation + 1",
    )
    .bind(CHANNEL)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let (legacy_pairs, legacy_boundary) =
        fetch_recent_channel_prompt_context(&pool, CHANNEL, 3).await?;

    record_fresh_goal_without_selector(&pool).await?;
    let after_fresh = prompt_boundary_session(&pool).await?;

    pool.close().await;
    db.drop().await;
    assert!(
        legacy_boundary.is_none(),
        "legacy clear exposed the consumed boundary: {legacy_boundary:?}"
    );
    assert!(legacy_pairs.is_empty());
    assert_eq!(after_fresh, None, "fresh goal inherited a consumed session");
    Ok(())
}

#[tokio::test]
async fn recent_context_reclear_preserves_unconsumed_and_replaces_with_the_new_session_pg()
-> Result<()> {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_reclear_context",
        "recent context re-clear",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    assert!(persist_turn_db(Some(&pool), entry("session-a")).await?);
    context_boundary(&pool, Some("session-a")).await?;
    context_boundary(&pool, None).await?;
    let after_reclear = prompt_boundary_session(&pool).await?;

    let fence = capture_channel_clear_fence(Some(&pool), CHANNEL).await;
    assert!(persist_turn_db_with_clear_fence(Some(&pool), entry("session-b"), Some(fence)).await?);
    assert_eq!(prompt_boundary_session(&pool).await?, None);
    context_boundary(&pool, Some("session-b")).await?;
    let after_replacement = prompt_boundary_session(&pool).await?;

    let fence = capture_channel_clear_fence(Some(&pool), CHANNEL).await;
    assert!(
        persist_turn_db_with_clear_fence(Some(&pool), entry("completed-b"), Some(fence)).await?
    );
    context_boundary(&pool, None).await?;
    let after_consumed = prompt_boundary_session(&pool).await?;

    pool.close().await;
    db.drop().await;
    assert_eq!(after_reclear.as_deref(), Some("session-a"));
    assert_eq!(after_replacement.as_deref(), Some("session-b"));
    assert_eq!(after_consumed, None);
    Ok(())
}

#[tokio::test]
async fn recent_context_consumes_on_first_visible_post_clear_completion_pg() -> Result<()> {
    let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
        "agentdesk_context_consumption",
        "recent context consumption",
    )
    .await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    assert!(persist_turn_db(Some(&pool), entry("before")).await?);
    context_boundary(&pool, Some("session-a")).await?;
    let fence = capture_channel_clear_fence(Some(&pool), CHANNEL).await;

    let assert_previous = |id| assert_eq!(id, Some("session-a".to_owned()));
    assert_previous(prompt_boundary_session(&pool).await?);
    assert!(
        persist_turn_db_with_clear_fence(Some(&pool), entry("before"), Some(fence.clone())).await?
    );
    assert_previous(prompt_boundary_session(&pool).await?);
    for channel_context in [false, true] {
        assert!(
            persist_turn_db_in_context(
                Some(&pool),
                entry("excluded"),
                Some(fence.clone()),
                channel_context,
            )
            .await?
        );
        assert_previous(prompt_boundary_session(&pool).await?);
    }

    pool.close().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    assert_previous(prompt_boundary_session(&pool).await?);
    for _ in 0..2 {
        assert!(
            persist_turn_db_with_clear_fence(Some(&pool), entry("visible"), Some(fence.clone()))
                .await?
        );
        let (pairs, boundary) = fetch_recent_channel_prompt_context(&pool, CHANNEL, 3).await?;
        assert!(boundary.is_none());
        assert_eq!(
            pairs,
            [ChannelTranscriptPair {
                user_message: "fresh input".into(),
                assistant_message: "fresh answer".into(),
            }]
        );
    }
    pool.close().await;
    let pool = db.connect_and_migrate_with_max_connections(4).await;
    assert_eq!(prompt_boundary_session(&pool).await?, None);
    pool.close().await;
    db.drop().await;
    Ok(())
}

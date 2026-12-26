use super::*;

pub fn placed_execution(
    raw: Option<&Value>,
    identity: &[Option<String>; 4],
) -> Option<HostedExecution> {
    let HostedRecord::Known(record) = HostedRecord::decode(raw) else {
        return None;
    };
    (record.location.is_some() && owner_matches_row(&record.owner, identity)).then_some(*record)
}

pub async fn active_dispatch_pg(pool: &PgPool, session_id: i64) -> Result<Option<String>, String> {
    sqlx::query_scalar("SELECT active_dispatch_id FROM sessions WHERE id = $1")
        .bind(session_id)
        .fetch_one(pool)
        .await
        .map_err(|error| format!("load active dispatch: {error}"))
}

pub async fn disconnect_retired_pg(
    pool: &PgPool,
    session_id: i64,
    record: &HostedExecution,
    dispatch: Option<&str>,
    keep_provider_session: bool,
) -> Result<bool, String> {
    let owner = &record.owner;
    let updated = sqlx::query(
        "UPDATE sessions
         SET status = 'disconnected', active_dispatch_id = NULL,
             claude_session_id = CASE WHEN $10 THEN claude_session_id END
         WHERE id = $1
           AND hosted_execution->>'state' = 'retired'
           AND hosted_execution->>'execution_nonce' = $2
           AND hosted_execution->'owner'->>'provider' = $3
           AND hosted_execution->'owner'->>'discord_token_hash' = $4
           AND hosted_execution->'owner'->>'channel_id' = $5
           AND hosted_execution->'owner'->>'logical_key' = $6
           AND hosted_execution->'owner'->>'owner_node' = $7
           AND hosted_execution->'owner'->>'runtime_root' = $8
           AND (active_dispatch_id IS NULL OR active_dispatch_id = $9::TEXT)
           AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)",
    )
    .bind(session_id)
    .bind(&record.execution_nonce)
    .bind(&owner.provider)
    .bind(&owner.discord_token_hash)
    .bind(&owner.channel_id)
    .bind(&owner.logical_key)
    .bind(&owner.owner_node)
    .bind(&owner.runtime_root)
    .bind(dispatch)
    .bind(keep_provider_session)
    .execute(pool)
    .await
    .map_err(|error| format!("disconnect retired session: {error}"))?;
    Ok(updated.rows_affected() == 1)
}

pub async fn clear_retired_selector_pg(
    pool: &PgPool,
    session_id: i64,
    record: &HostedExecution,
) -> Result<bool, String> {
    let owner = &record.owner;
    let updated = sqlx::query(
        "UPDATE sessions
         SET status = 'disconnected', active_dispatch_id = NULL, tokens = 0,
             claude_session_id = NULL, raw_provider_session_id = NULL,
             claude_session_id_recorded_at = NULL,
             raw_provider_transcript_len_watermark = 0,
             raw_provider_transcript_watermark_session_id = NULL,
             raw_provider_transcript_growth_proven = FALSE,
             provider_resume_fence = CASE WHEN $3 = 'claude' THEN $9 ELSE provider_resume_fence END
         WHERE id = $1
           AND hosted_execution->>'state' = 'retired'
           AND hosted_execution->>'execution_nonce' = $2
           AND hosted_execution->'owner'->>'provider' = $3
           AND hosted_execution->'owner'->>'discord_token_hash' = $4
           AND hosted_execution->'owner'->>'channel_id' = $5
           AND hosted_execution->'owner'->>'logical_key' = $6
           AND hosted_execution->'owner'->>'owner_node' = $7
           AND hosted_execution->'owner'->>'runtime_root' = $8
           AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)",
    )
    .bind(session_id)
    .bind(&record.execution_nonce)
    .bind(&owner.provider)
    .bind(&owner.discord_token_hash)
    .bind(&owner.channel_id)
    .bind(&owner.logical_key)
    .bind(&owner.owner_node)
    .bind(&owner.runtime_root)
    .bind(crate::db::dispatched_sessions::provider_resume_fence::new_payload())
    .execute(pool)
    .await
    .map_err(|error| format!("clear retired session selector: {error}"))?;
    Ok(updated.rows_affected() == 1)
}

pub async fn move_fingerprint(
    pool: &PgPool,
    observed: &HostedObservation,
) -> Result<Option<Value>, sqlx::Error> {
    sqlx::query_scalar("SELECT jsonb_build_array(active_turn_nonce,dispatched_origin_turn_nonce,claude_session_id,raw_provider_session_id,provider_resume_fence) FROM sessions WHERE id=$1 AND hosted_execution=$2")
        .bind(observed.session_id).bind(&observed.raw).fetch_optional(pool).await
}

pub async fn release_for_move_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    observed: &HostedObservation,
    fingerprint: &Value,
) -> Result<bool, sqlx::Error> {
    let HostedRecord::Known(record) = &observed.record else {
        return Ok(false);
    };
    if record.state != HostedState::Retired || record.external().is_some() {
        return Ok(false);
    }
    let changed = sqlx::query(
        "UPDATE sessions SET hosted_execution=NULL, status='disconnected',
             claude_session_id=NULL, raw_provider_session_id=NULL, claude_session_id_recorded_at=NULL,
             raw_provider_transcript_len_watermark=0, raw_provider_transcript_watermark_session_id=NULL,
             raw_provider_transcript_growth_proven=FALSE, tokens=0, active_turn_nonce=NULL, dispatched_origin_turn_nonce=NULL
         WHERE id=$1 AND hosted_execution=$2 AND identity_kind='discord_channel'
           AND provider=$3 AND discord_token_hash=$4 AND channel_id=$5
           AND external_source_key IS NULL AND active_dispatch_id IS NULL AND status IN ('idle','disconnected','aborted')
           AND jsonb_build_array(active_turn_nonce,dispatched_origin_turn_nonce,claude_session_id,raw_provider_session_id,provider_resume_fence)=$7
           AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)
           AND NOT EXISTS (SELECT 1 FROM hosted_resume_targets t WHERE t.session_id=sessions.id
               AND t.evidence->'operator_resume'->>'predecessor'=$6
               AND t.evidence->'operator_resume'->>'completed'='false')",
    ).bind(observed.session_id).bind(&observed.raw).bind(&record.owner.provider)
     .bind(&record.owner.discord_token_hash).bind(&record.owner.channel_id)
     .bind(&record.execution_nonce).bind(fingerprint).execute(&mut **tx).await?;
    Ok(changed.rows_affected() == 1)
}

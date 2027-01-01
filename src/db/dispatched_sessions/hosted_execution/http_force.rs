use super::*;

pub fn placed_execution(
    raw: Option<&Value>,
    identity: &[Option<String>; 4],
) -> Option<HostedExecution> {
    let HostedRecord::Known(record) = HostedRecord::decode(raw) else {
        return None;
    };
    ((record.location.is_some() || record.direct) && owner_matches_row(&record.owner, identity))
        .then_some(*record)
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
         SET status = 'disconnected', active_dispatch_id = NULL, active_children = 0,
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
           AND NOT EXISTS (SELECT FROM sessions child WHERE child.parent_session_id=$1 AND child.closed_at IS NULL)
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

pub async fn clear_after_retirement_pg(
    pool: &PgPool,
    id: i64,
    expected: &HostedExecution,
) -> Result<bool, String> {
    let Some(row) = HostedObservation::retired_pg(pool, id, expected).await else {
        return Ok(false);
    };
    clear_retired_selector_pg(pool, &row).await
}

pub async fn clear_retired_selector_pg(
    pool: &PgPool,
    row: &HostedObservation,
) -> Result<bool, String> {
    let Some((record, raw)) = row
        .execution()
        .filter(|(r, _)| r.state == HostedState::Retired)
    else {
        return Ok(false);
    };
    let updated = sqlx::query(
        "UPDATE sessions
         SET status = 'disconnected', active_dispatch_id = NULL, tokens = 0,
             claude_session_id = NULL, raw_provider_session_id = NULL,
             claude_session_id_recorded_at = NULL,
             raw_provider_transcript_len_watermark = 0,
             raw_provider_transcript_watermark_session_id = NULL,
             raw_provider_transcript_growth_proven = FALSE,
             provider_resume_fence = CASE WHEN $3 = 'claude' THEN $4 ELSE provider_resume_fence END
         WHERE id = $1 AND hosted_execution = $2 AND provider = $3
           AND identity_kind = 'discord_channel' AND discord_token_hash = $5 AND channel_id = $6
           AND NOT replay_session_held(current_replay_receipt_id, active_dispatch_id)",
    )
    .bind(row.session_id())
    .bind(raw)
    .bind(&record.owner.provider)
    .bind(crate::db::dispatched_sessions::provider_resume_fence::new_payload())
    .bind(&record.owner.discord_token_hash)
    .bind(&record.owner.channel_id)
    .execute(pool)
    .await
    .map_err(|error| format!("clear retired session selector: {error}"))?;
    Ok(updated.rows_affected() == 1)
}

pub async fn detach_retired(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: i64,
    key: &str,
    record: &HostedExecution,
) -> Result<bool, sqlx::Error> {
    if record.state != HostedState::Retired {
        return Ok(false);
    }
    let raw = sqlx::query_scalar::<_, Value>(
        "SELECT hosted_execution FROM sessions WHERE id=$1 AND session_key=$2 AND hosted_execution IS NOT NULL",
    ).bind(row).bind(key).fetch_optional(&mut **tx).await?;
    if !matches!(HostedRecord::decode(raw.as_ref()), HostedRecord::Known(current) if *current == *record)
    {
        return Ok(false);
    }
    sqlx::query("UPDATE sessions SET hosted_execution=NULL,status='disconnected',instance_id=NULL
                WHERE id=$1 AND session_key=$2 AND hosted_execution=$3 AND active_dispatch_id IS NULL
                AND NOT replay_session_held(current_replay_receipt_id,active_dispatch_id)")
        .bind(row).bind(key).bind(raw).execute(&mut **tx).await.map(|changed| changed.rows_affected()==1)
}

const QUIET_CHANNEL: &str = "s.active_turn_nonce IS NULL AND s.closed_at IS NULL
    AND session_idle_status(s, NULL) = 'disconnected'
    AND NULLIF(s.thread_channel_id, '') IS NULL
    AND (NULLIF(BTRIM(s.instance_id),'') IS NULL
        OR BTRIM(s.instance_id) = s.hosted_execution->'owner'->>'owner_node'
        OR (runtime.single_node AND BTRIM(s.instance_id) = 'single-node'))
    AND NOT EXISTS (SELECT FROM intake_session_owners o WHERE o.provider=s.provider
        AND o.raw_channel_id=s.channel_id AND o.status='active'
        AND NULLIF(BTRIM(o.owner_instance_id),'') <> s.hosted_execution->'owner'->>'owner_node'
        AND NOT (runtime.single_node AND BTRIM(o.owner_instance_id) = 'single-node'))
    AND NOT EXISTS (SELECT FROM kv_meta m WHERE m.setting_name='channel_ai' AND m.scope_key=s.channel_id
        AND CASE WHEN m.setting_name='channel_ai' THEN
          NULLIF(m.value::jsonb->>'provider','') <> s.provider OR m.value::jsonb->>'previous' IS NOT NULL END)
    AND NOT EXISTS (SELECT FROM sessions p WHERE p.channel_id=s.channel_id AND p.provider<>s.provider
        AND p.closed_at IS NULL AND (p.status NOT IN ('idle','disconnected','aborted')
            OR p.active_turn_nonce IS NOT NULL OR p.active_children > 0
            OR session_idle_status(p, NULL) <> 'disconnected'
            OR EXISTS (SELECT FROM sessions child WHERE child.parent_session_id=p.id AND child.closed_at IS NULL)))";

fn single_node() -> bool {
    crate::services::platform::SELF_INSTANCE_ID
        .get()
        .is_some_and(|id| id == "single-node")
}

pub async fn idle_conversations(
    pool: &PgPool,
    token: &str,
    provider: &str,
    node: &str,
) -> sqlx::Result<Vec<(String, String, String)>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT channel_id,session_key,cwd FROM sessions s
         CROSS JOIN (SELECT $4::boolean AS single_node) runtime
         WHERE identity_kind='discord_channel' AND discord_token_hash=$1 AND provider=$2
           AND hosted_execution->'owner'->>'owner_node'=$3 AND hosted_execution->'ownership' IS NULL
           AND COALESCE(raw_provider_session_id, claude_session_id) IS NOT NULL AND cwd IS NOT NULL AND session_key IS NOT NULL
           AND {UNOCCUPIED} AND {QUIET_CHANNEL}"
    ))).bind(token).bind(provider).bind(node).bind(single_node()).fetch_all(pool).await
}

impl HostedObservation {
    pub async fn set_resume_fence_pg(
        &self,
        pool: &PgPool,
        expiry: Option<(
            &crate::db::session_transcripts::PreviousProviderSession,
            bool,
        )>,
    ) -> Result<bool, String> {
        let Some((record, raw)) = self.execution() else {
            return Ok(false);
        };
        let owner = &record.owner;
        let db = |e: sqlx::Error| e.to_string();
        let mut tx = pool.begin().await.map_err(db)?;
        let scheduled = expiry.is_some_and(|(_, scheduled)| scheduled);
        if scheduled {
            let id = crate::domain::intake_identity::OwnerIdentity::new(
                &owner.provider,
                &owner.channel_id,
            );
            if !sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_xact_lock($1)")
                .bind(id.advisory_key())
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?
            {
                return Ok(false);
            }
        }
        if let Some((previous, _)) = expiry {
            crate::db::session_transcripts::record_idle_boundary(
                &mut tx,
                &owner.channel_id,
                self.session_id(),
                previous,
                !scheduled,
            )
            .await
            .map_err(|e| e.to_string())?;
        }
        let updated = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE sessions s
         SET provider_resume_fence = CASE WHEN $2 = 'claude' THEN $6 ELSE provider_resume_fence END,
             claude_session_id = NULL,
             raw_provider_session_id = NULL, claude_session_id_recorded_at = NULL,
             raw_provider_transcript_len_watermark = 0,
             raw_provider_transcript_watermark_session_id = NULL,
             raw_provider_transcript_growth_proven = FALSE
         FROM (SELECT $9::boolean AS single_node) runtime
         WHERE id = $1 AND provider = $2 AND identity_kind = 'discord_channel'
           AND discord_token_hash = $3 AND channel_id = $4 AND hosted_execution = $5
           AND ($7::TEXT IS NULL OR COALESCE(raw_provider_session_id, claude_session_id) = $7)
           AND (NOT $8 OR ({UNOCCUPIED} AND {QUIET_CHANNEL}))"
        )))
        .bind(self.session_id())
        .bind(&owner.provider)
        .bind(&owner.discord_token_hash)
        .bind(&owner.channel_id)
        .bind(raw)
        .bind(crate::db::dispatched_sessions::provider_resume_fence::new_payload())
        .bind(expiry.map(|(previous, _)| &previous.session_id))
        .bind(scheduled)
        .bind(single_node())
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("set exact execution provider resume fence: {error}"))?;
        if updated.rows_affected() != 1 {
            return Ok(false);
        }
        tx.commit().await.map_err(db)?;
        Ok(true)
    }
}

use sqlx::{Postgres, Transaction};

use super::{
    CanonicalSessionIdentity, HookSessionUpsertError, SessionIdentityConflictKind, conflict,
    database_error,
};
use crate::db::dispatched_sessions::HookSessionUpsert;

pub(super) async fn update_target(
    tx: &mut Transaction<'_, Postgres>,
    session_id: i64,
    params: &HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
    expected_terminal_nonce: Option<&str>,
) -> Result<(), HookSessionUpsertError> {
    let terminal_actor_fenced = expected_terminal_nonce.is_some();
    let updated = sqlx::query(
        "UPDATE sessions SET
            status = CASE
              WHEN lower($2) = 'idle' OR (lower($2) = 'awaiting_bg'
               AND COALESCE(active_children, 0) = 0
               AND NOT EXISTS (
                   SELECT 1 FROM sessions child
                    WHERE child.parent_session_id = sessions.id
                      AND child.closed_at IS NULL
               ))
              THEN CASE WHEN hosted_execution->>'state' = 'retired'
                        THEN session_idle_status(sessions, hosted_execution)
                        ELSE 'idle' END
              ELSE $2
            END,
            instance_id = COALESCE(NULLIF(BTRIM($3), ''), instance_id),
            provider = $4,
            session_info = COALESCE($5, session_info),
            model = COALESCE($6, model),
            tokens = CASE WHEN $7::BIGINT IS NOT NULL THEN $7 ELSE tokens END,
            tokens_updated_at = CASE WHEN $7 IS NOT NULL THEN NOW() ELSE tokens_updated_at END,
            cwd = COALESCE($8, cwd),
            agent_id = COALESCE(NULLIF(BTRIM($9), ''), NULLIF(BTRIM(agent_id), '')),
            thread_channel_id = COALESCE($10, thread_channel_id),
            channel_id = COALESCE($11, channel_id),
            identity_kind = COALESCE($12, identity_kind),
            discord_token_hash = COALESCE($13, discord_token_hash),
            claude_session_id = COALESCE($14, claude_session_id),
            claude_session_id_recorded_at = CASE
              WHEN $14 IS NULL THEN claude_session_id_recorded_at
              WHEN claude_session_id IS DISTINCT FROM $14 THEN NOW()
              ELSE COALESCE(claude_session_id_recorded_at, NOW())
            END,
            raw_provider_session_id = COALESCE($15, raw_provider_session_id),
            active_turn_nonce = COALESCE($16, active_turn_nonce),
            dispatched_origin_turn_nonce = CASE
              WHEN $16 IS NULL THEN dispatched_origin_turn_nonce
              WHEN $17 THEN $16
              ELSE NULL
            END,
            last_heartbeat = NOW()
         WHERE id = $1
           AND (NOT $18 OR active_turn_nonce IS NOT DISTINCT FROM $19)
           AND NOT (lower($2) = 'turn_active'
                    AND (hosted_execution->>'state') IS NOT DISTINCT FROM 'retired'
                    AND status IS DISTINCT FROM 'turn_active'
                    AND ($16::TEXT IS NULL OR $16 IS NOT DISTINCT FROM active_turn_nonce))",
    )
    .bind(session_id)
    .bind(params.status)
    .bind(params.instance_id)
    .bind(params.provider)
    .bind(params.session_info)
    .bind(params.model)
    .bind(params.tokens)
    .bind(params.cwd)
    .bind(params.agent_id)
    .bind(params.thread_channel_id)
    .bind(params.channel_id)
    .bind(identity.map(|value| value.kind.as_str()))
    .bind(identity.map(|value| value.discord_token_hash))
    .bind(params.claude_session_id)
    .bind(params.raw_provider_session_id)
    .bind(params.turn_start_nonce)
    .bind(params.dispatched_origin)
    .bind(terminal_actor_fenced)
    .bind(expected_terminal_nonce)
    .execute(&mut **tx)
    .await
    .map_err(database_error)?;
    if updated.rows_affected() == 0 && terminal_actor_fenced {
        return Err(conflict(
            SessionIdentityConflictKind::OwnershipMismatch,
            "hook session actor state changed after observation",
        ));
    }
    Ok(())
}

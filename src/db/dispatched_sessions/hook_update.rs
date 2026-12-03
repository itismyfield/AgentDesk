use sqlx::{Postgres, Transaction};

use super::{
    CanonicalSessionIdentity, HookSessionUpsertError, HookSessionUpsertOutcome, SessionEvidence,
    SessionIdentityConflictKind, conflict, database_error, key_promotion, preserve_alias,
    retired_status_fence::retired_revival_fence,
};
use crate::db::dispatched_sessions::HookSessionUpsert;

pub(super) async fn update_existing(
    tx: &mut Transaction<'_, Postgres>,
    target: SessionEvidence,
    params: &HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
    expected_actor: Option<(Option<&str>, Option<&str>)>,
    alias_nonce: Option<&str>,
    registration: Option<&key_promotion::RegistrationWitness<'_>>,
) -> Result<(HookSessionUpsertOutcome, i64), HookSessionUpsertError> {
    let stale_dispatch = if let Some(dispatch_id) = params.active_dispatch_id {
        discard_stale_dispatch_report(tx, target.id, dispatch_id, expected_actor, alias_nonce)
            .await?
    } else {
        false
    };
    let (session_key, applied) = if stale_dispatch {
        if expected_actor.is_some() {
            return Err(actor_state_changed());
        }
        (target.session_key, false)
    } else {
        let applied =
            update_target(tx, target.id, params, identity, expected_actor, alias_nonce).await?;
        let session_key = if let Some(witness) = registration {
            key_promotion::promote_primary(tx, &target, witness).await?
        } else {
            preserve_alias(tx, params.session_key, target.id).await?;
            target.session_key
        };
        (session_key, applied)
    };
    Ok((
        HookSessionUpsertOutcome {
            inserted: false,
            session_key,
            applied,
            stale_dispatch,
        },
        target.id,
    ))
}

async fn discard_stale_dispatch_report(
    tx: &mut Transaction<'_, Postgres>,
    session_id: i64,
    dispatch_id: &str,
    expected_actor: Option<(Option<&str>, Option<&str>)>,
    expected_terminal_nonce: Option<&str>,
) -> Result<bool, HookSessionUpsertError> {
    // The identity resolver already holds the session row lock.
    let (current_dispatch_id, active_nonce, status): (
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT active_dispatch_id, active_turn_nonce, status FROM sessions WHERE id = $1",
    )
    .bind(session_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(database_error)?;
    let Some(current_dispatch_id) = current_dispatch_id
        .as_deref()
        .filter(|id| !id.trim().is_empty() && *id != dispatch_id)
    else {
        return Ok(false);
    };

    // Preserve actor conflicts even when a dispatch check will skip the UPDATE.
    if expected_actor.is_some_and(|actor| actor != (status.as_deref(), active_nonce.as_deref()))
        || expected_terminal_nonce.is_some_and(|nonce| Some(nonce) != active_nonce.as_deref())
    {
        return Err(actor_state_changed());
    }

    let (card_id, current_card_id, newer): (Option<String>, Option<String>, Option<bool>) =
        sqlx::query_as(
            "SELECT reported.kanban_card_id, linked.kanban_card_id,
                    reported.created_at > linked.created_at
             FROM (VALUES ($1::TEXT, $2::TEXT)) AS ids(reported_id, current_id)
             LEFT JOIN task_dispatches reported ON reported.id = ids.reported_id
             LEFT JOIN task_dispatches linked ON linked.id = ids.current_id",
        )
        .bind(dispatch_id)
        .bind(current_dispatch_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(database_error)?;
    let reason = match (card_id.as_deref(), current_card_id.as_deref(), newer) {
        (Some(reported), Some(current), _) if reported != current => "different_card",
        (None, _, _) | (_, None, _) => "unknown_card",
        (_, _, None) => "unknown_creation_time",
        (_, _, Some(false)) => "not_newer",
        (_, _, Some(true)) => return Ok(false),
    };
    tracing::info!(
        dispatch_id,
        card_id = card_id.as_deref().unwrap_or_default(),
        current_dispatch_id,
        reason,
        "discarded stale session webhook dispatch report"
    );
    Ok(true)
}

fn actor_state_changed() -> HookSessionUpsertError {
    conflict(
        SessionIdentityConflictKind::OwnershipMismatch,
        "hook session actor state changed after observation",
    )
}

async fn update_target(
    tx: &mut Transaction<'_, Postgres>,
    session_id: i64,
    params: &HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
    expected_actor: Option<(Option<&str>, Option<&str>)>,
    expected_terminal_nonce: Option<&str>,
) -> Result<bool, HookSessionUpsertError> {
    // Recheck background occupancy under the parent lock so a late terminal
    // publication cannot restore awaiting_bg after the last child closed.
    let terminal_actor_fenced = expected_terminal_nonce.is_some();
    let updated = sqlx::query(concat!(
        "UPDATE sessions SET
            status = CASE
              WHEN lower($2) = 'awaiting_bg'
               AND COALESCE(active_children, 0) = 0
               AND NOT EXISTS (
                   SELECT 1 FROM sessions child
                    WHERE child.parent_session_id = sessions.id
                      AND child.closed_at IS NULL
               )
              THEN 'idle'
              ELSE $2
            END,
            instance_id = COALESCE(NULLIF(BTRIM($3), ''), instance_id),
            provider = $4,
            session_info = COALESCE($5, session_info),
            model = COALESCE($6, model),
            tokens = CASE WHEN $7 IS NOT NULL THEN $7 ELSE tokens END,
            tokens_updated_at = CASE WHEN $7 IS NOT NULL THEN NOW() ELSE tokens_updated_at END,
            cwd = COALESCE($8, cwd),
            active_dispatch_id = CASE
              WHEN lower($2) IN ('disconnected', 'aborted') THEN NULL
              WHEN $9 IS NOT NULL THEN $9
              ELSE active_dispatch_id
            END,
            agent_id = COALESCE(NULLIF(BTRIM($10), ''), NULLIF(BTRIM(agent_id), '')),
            thread_channel_id = COALESCE($11, thread_channel_id),
            channel_id = COALESCE($12, channel_id),
            identity_kind = COALESCE($13, identity_kind),
            discord_token_hash = COALESCE($14, discord_token_hash),
            claude_session_id = COALESCE($15, claude_session_id),
            claude_session_id_recorded_at = CASE
              WHEN $15 IS NULL THEN claude_session_id_recorded_at
              WHEN claude_session_id IS DISTINCT FROM $15 THEN NOW()
              ELSE COALESCE(claude_session_id_recorded_at, NOW())
            END,
            raw_provider_session_id = COALESCE($16, raw_provider_session_id),
            active_turn_nonce = COALESCE($17, active_turn_nonce),
            dispatched_origin_turn_nonce = CASE
              WHEN $17 IS NULL THEN dispatched_origin_turn_nonce
              WHEN $18 THEN $17
              ELSE NULL
            END,
            last_heartbeat = NOW()
         WHERE id = $1 AND (NOT $19 OR (
             active_turn_nonce IS NOT DISTINCT FROM $20 AND status IS NOT DISTINCT FROM $21))
           AND (NOT $22 OR active_turn_nonce IS NOT DISTINCT FROM $23)
           AND ",
        retired_revival_fence!()
    ))
    .bind(session_id)
    .bind(params.status)
    .bind(params.instance_id)
    .bind(params.provider)
    .bind(params.session_info)
    .bind(params.model)
    .bind(params.tokens)
    .bind(params.cwd)
    .bind(params.active_dispatch_id)
    .bind(params.agent_id)
    .bind(params.thread_channel_id)
    .bind(params.channel_id)
    .bind(identity.map(|value| value.kind.as_str()))
    .bind(identity.map(|value| value.discord_token_hash))
    .bind(params.claude_session_id)
    .bind(params.raw_provider_session_id)
    .bind(params.turn_start_nonce)
    .bind(params.dispatched_origin)
    .bind(expected_actor.is_some())
    .bind(expected_actor.and_then(|(_, nonce)| nonce))
    .bind(expected_actor.and_then(|(status, _)| status))
    .bind(terminal_actor_fenced)
    .bind(expected_terminal_nonce)
    .execute(&mut **tx)
    .await
    .map_err(database_error)?;
    if (expected_actor.is_some() || terminal_actor_fenced) && updated.rows_affected() != 1 {
        return Err(actor_state_changed());
    }
    Ok(updated.rows_affected() == 1)
}

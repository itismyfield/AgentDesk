use sqlx::{Postgres, Transaction};

use super::{
    CanonicalSessionIdentity, HookSessionUpsertError, HookSessionUpsertOutcome, SessionEvidence,
    SessionIdentityConflictKind, conflict, database_error, key_promotion, preserve_alias,
    retired_status_fence::retired_revival_fence,
};
use crate::db::dispatched_sessions::HookSessionUpsert;
use crate::db::session_status::is_terminal_status;

pub(super) async fn update_existing(
    tx: &mut Transaction<'_, Postgres>,
    target: SessionEvidence,
    params: &HookSessionUpsert<'_>,
    identity: Option<CanonicalSessionIdentity<'_>>,
    expected_actor: Option<(Option<&str>, Option<&str>)>,
    alias_nonce: Option<&str>,
    registration: Option<&key_promotion::RegistrationWitness<'_>>,
) -> Result<(HookSessionUpsertOutcome, i64), HookSessionUpsertError> {
    let (applied, stale_dispatch) =
        update_target(tx, target.id, params, identity, expected_actor, alias_nonce).await?;
    let session_key = if stale_dispatch {
        target.session_key
    } else if let Some(witness) = registration {
        key_promotion::promote_primary(tx, &target, witness).await?
    } else {
        preserve_alias(tx, params.session_key, target.id).await?;
        target.session_key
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
) -> Result<(bool, bool), HookSessionUpsertError> {
    // Evaluate both fences and update under the session row lock held by the identity resolver.
    // A stale dispatch must skip the entire UPDATE, including status and heartbeat.
    // Check background occupancy under the same lock when resolving awaiting_bg.
    let terminal_actor_fenced = expected_terminal_nonce.is_some();
    let release = is_terminal_status(params.status);
    let (fence_matches, stale_reason, current_dispatch_id, card_id, applied): (
        bool,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
    ) = sqlx::query_as(concat!(
        "WITH target AS (
            SELECT active_dispatch_id,
                   (NOT $19 OR (active_turn_nonce IS NOT DISTINCT FROM $20
                                AND status IS NOT DISTINCT FROM $21))
                   AND (NOT $22 OR active_turn_nonce IS NOT DISTINCT FROM $23)
                   AND ",
        retired_revival_fence!(),
        " AS fence_matches
            FROM sessions WHERE id = $1
         ), report AS (
            SELECT target.*, reported.kanban_card_id,
                   CASE
                     WHEN active_dispatch_id IS NULL OR active_dispatch_id !~ '[^[:space:]]'
                       OR active_dispatch_id = $9 THEN NULL
                     WHEN $9 IS NULL AND (NOT $24 OR $19 OR $22) THEN NULL
                     WHEN $24 THEN 'stale_release'
                     WHEN reported.kanban_card_id IS NULL
                       OR linked.kanban_card_id IS NULL THEN 'unknown_card'
                     WHEN reported.kanban_card_id <> linked.kanban_card_id THEN 'different_card'
                     WHEN reported.created_at IS NULL
                       OR linked.created_at IS NULL THEN 'unknown_creation_time'
                     WHEN reported.created_at <= linked.created_at THEN 'not_newer'
                   END AS stale_reason
            FROM target
            LEFT JOIN task_dispatches reported ON reported.id = $9
            LEFT JOIN task_dispatches linked ON linked.id = target.active_dispatch_id
                                              AND $9 IS NOT NULL AND NOT $24
         ), updated AS (
         UPDATE sessions SET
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
              WHEN $24 THEN NULL
              ELSE COALESCE($9, active_dispatch_id)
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
         WHERE id = $1 AND (SELECT fence_matches AND stale_reason IS NULL FROM report)
         RETURNING id
         )
         SELECT fence_matches, stale_reason, active_dispatch_id, kanban_card_id,
                EXISTS (SELECT 1 FROM updated) FROM report"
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
    .bind(release)
    .fetch_one(&mut **tx)
    .await
    .map_err(database_error)?;
    // Actor-pin callers require an applied write to return a new pin. Alias and terminal nonce
    // callers may get a no-op for a stale dispatch after their fence has matched.
    let stale_dispatch = stale_reason.is_some();
    if !applied
        && (expected_actor.is_some()
            || (terminal_actor_fenced && (!fence_matches || !stale_dispatch)))
    {
        return Err(actor_state_changed());
    }
    if let Some(reason) = stale_reason.as_deref() {
        tracing::info!(
            dispatch_id = params.active_dispatch_id,
            card_id = card_id.as_deref().unwrap_or_default(),
            current_dispatch_id = current_dispatch_id.as_deref(),
            reason,
            "discarded stale session webhook dispatch report"
        );
    }
    Ok((applied, stale_dispatch))
}

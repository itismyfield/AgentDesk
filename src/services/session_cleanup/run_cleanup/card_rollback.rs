use sqlx::{PgPool, Postgres, Transaction};

/// Open and commit a transaction around the shared rollback body for an outbox
/// card. Only Some generation tokens are permitted to reach this wrapper.
pub(super) async fn perform_card_rollback_on_pg(
    pool: &PgPool,
    card_id: &str,
    expected_dispatch_id: Option<&str>,
    source: &str,
) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin card rollback transaction for {card_id}: {error}"))?;
    perform_card_rollback_on_tx(&mut tx, card_id, expected_dispatch_id, source).await?;
    tx.commit()
        .await
        .map_err(|error| format!("commit card rollback for {card_id}: {error}"))
}

/// Apply the complete card rollback inside the caller's transaction.
///
/// The cancel path uses this directly for a NULL generation, while the outbox
/// wrapper uses it for a replay-safe Some generation. Keeping the status and
/// generation guards, active-dispatch check, state transition, review/clock/PM
/// reset, audit, and worktree scrub in this single body prevents the two paths
/// from drifting.
pub(crate) async fn perform_card_rollback_on_tx(
    tx: &mut Transaction<'_, Postgres>,
    card_id: &str,
    expected_dispatch_id: Option<&str>,
    source: &str,
) -> Result<(), String> {
    let (current_status, current_dispatch_id): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, latest_dispatch_id FROM kanban_cards WHERE id = $1 FOR UPDATE",
    )
    .bind(card_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| format!("load locked card status and dispatch id {card_id}: {error}"))?
    .unwrap_or_default();

    let Some(from_status) = current_status else {
        return Ok(());
    };
    if !matches!(from_status.as_str(), "requested" | "in_progress") {
        return Ok(());
    }

    // A Some token that already rolled back now sees NULL and self-invalidates;
    // any other mismatch skips without claiming what lifecycle produced it.
    if expected_dispatch_id != current_dispatch_id.as_deref() {
        return Ok(());
    }

    let has_active_dispatch = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
             SELECT 1
             FROM task_dispatches
             WHERE kanban_card_id = $1 AND status IN ('pending', 'dispatched')
         )",
    )
    .bind(card_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| format!("check active dispatches for card {card_id}: {error}"))?;
    if has_active_dispatch {
        // Quiet permanent give-up: the outbox caller treats this as success and
        // deletes the row, so this card rollback receives no retry.
        return Ok(());
    }

    update_status(tx, card_id, "ready")
        .await
        .map_err(|error| format!("update card status for {card_id}: {error}"))?;

    set_latest_dispatch_id(tx, card_id, None)
        .await
        .map_err(|error| format!("clear dispatch id for {card_id}: {error}"))?;

    set_review_status(tx, card_id, None)
        .await
        .map_err(|error| format!("clear review status for {card_id}: {error}"))?;

    sqlx::query(
        "UPDATE kanban_cards
         SET review_round = 0,
             review_notes = NULL,
             suggestion_pending_at = NULL,
             review_entered_at = NULL,
             awaiting_dod_at = NULL,
             blocked_reason = NULL,
             updated_at = NOW()
         WHERE id = $1",
    )
    .bind(card_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("reset card cleanup fields {card_id}: {error}"))?;

    sqlx::query(
        "INSERT INTO card_review_state (
            card_id, review_round, state, pending_dispatch_id, last_verdict, last_decision,
            decided_by, decided_at, approach_change_round, session_reset_round, review_entered_at, updated_at
         ) VALUES (
            $1, 0, 'idle', NULL, NULL, NULL,
            NULL, NULL, NULL, NULL, NULL, NOW()
         )
         ON CONFLICT (card_id) DO UPDATE SET
            review_round = 0,
            state = 'idle',
            pending_dispatch_id = NULL,
            last_verdict = NULL,
            last_decision = NULL,
            decided_by = NULL,
            decided_at = NULL,
            approach_change_round = NULL,
            session_reset_round = NULL,
            review_entered_at = NULL,
            updated_at = NOW()",
    )
    .bind(card_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("reset card review state {card_id}: {error}"))?;

    crate::services::escalation_cooldown::clear_on_pg_tx(tx, card_id)
        .await
        .map_err(|error| format!("clear card escalation state {card_id}: {error}"))?;

    sqlx::query(
        "INSERT INTO kanban_audit_logs (card_id, from_status, to_status, source, result)
         VALUES ($1, $2, 'ready', $3, 'OK (run cleanup card rollback)')",
    )
    .bind(card_id)
    .bind(&from_status)
    .bind(source)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("insert kanban audit log {card_id}: {error}"))?;

    sqlx::query(
        "UPDATE task_dispatches
         SET context = CASE
                 WHEN context IS NULL OR context = '' THEN context
                 ELSE NULLIF(
                     (context::jsonb
                         - 'worktree_path'
                         - 'worktree_branch'
                         - 'completed_worktree_path'
                         - 'completed_branch'
                     )::text,
                     '{}'
                 )
             END,
             result = CASE
                 WHEN result IS NULL OR result = '' THEN result
                 ELSE NULLIF(
                     (result::jsonb
                         - 'worktree_path'
                         - 'worktree_branch'
                         - 'completed_worktree_path'
                         - 'completed_branch'
                     )::text,
                     '{}'
                 )
             END
         WHERE kanban_card_id = $1
           AND (
               (context IS NOT NULL AND context <> '' AND (
                   (context::jsonb) ? 'worktree_path'
                   OR (context::jsonb) ? 'worktree_branch'
                   OR (context::jsonb) ? 'completed_worktree_path'
                   OR (context::jsonb) ? 'completed_branch'
               ))
               OR (result IS NOT NULL AND result <> '' AND (
                   (result::jsonb) ? 'worktree_path'
                   OR (result::jsonb) ? 'worktree_branch'
                   OR (result::jsonb) ? 'completed_worktree_path'
                   OR (result::jsonb) ? 'completed_branch'
               ))
           )",
    )
    .bind(card_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("scrub dispatch worktree metadata {card_id}: {error}"))?;

    Ok(())
}

pub(crate) async fn update_status(
    tx: &mut Transaction<'_, Postgres>,
    card_id: &str,
    to: &str,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE kanban_cards
                 SET status = $1, updated_at = NOW()
                 WHERE id = $2",
    )
    .bind(to)
    .bind(card_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("update status for {card_id}: {error}"))?;
    Ok(())
}

pub(crate) async fn set_latest_dispatch_id(
    tx: &mut Transaction<'_, Postgres>,
    card_id: &str,
    dispatch_id: Option<&str>,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE kanban_cards
                 SET latest_dispatch_id = $1, updated_at = NOW()
                 WHERE id = $2",
    )
    .bind(dispatch_id)
    .bind(card_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("set latest_dispatch_id for {card_id}: {error}"))?;
    Ok(())
}

pub(crate) async fn set_review_status(
    tx: &mut Transaction<'_, Postgres>,
    card_id: &str,
    review_status: Option<&str>,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE kanban_cards
                 SET review_status = $1, updated_at = NOW()
                 WHERE id = $2",
    )
    .bind(review_status)
    .bind(card_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("set review_status for {card_id}: {error}"))?;
    Ok(())
}

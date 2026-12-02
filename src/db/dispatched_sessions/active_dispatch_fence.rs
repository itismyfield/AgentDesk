//! #8582: which hook reports may write a session row's `active_dispatch_id` slot.
//!
//! A reported dispatch takes the slot only when the slot is empty, already holds it, or — for a
//! live status — holds an older dispatch of the same card. A release (`disconnected`/`aborted`)
//! never takes over a slot, and a release that names no dispatch and carries no nonce fence
//! clears only an empty slot, since nothing proves it came from the slot's owner. Any other
//! report leaves the whole locked row untouched.

use sqlx::{Postgres, Transaction};

use super::retired_status_fence::retired_inactive_row;
use super::{HookSessionUpsertError, database_error};
use crate::db::session_status::is_terminal_status;

pub(super) enum SlotDecision<'a> {
    /// Run the row update with this reported dispatch.
    Write(Option<&'a str>),
    /// Leave the row as it is; the report lost to the current slot owner.
    SkipRow,
}

/// Screens a report against the slot of the session row the caller already holds `FOR UPDATE`.
pub(super) async fn screen_reported_dispatch<'a>(
    tx: &mut Transaction<'_, Postgres>,
    session_id: i64,
    status: &str,
    reported: Option<&'a str>,
    fenced: bool,
) -> Result<SlotDecision<'a>, HookSessionUpsertError> {
    let release = is_terminal_status(status);
    if reported.is_none() && (!release || fenced) {
        return Ok(SlotDecision::Write(None));
    }
    let (current, card, may_take): (Option<String>, Option<String>, bool) = sqlx::query_as(
        "SELECT s.active_dispatch_id, inc.kanban_card_id,
                COALESCE(s.active_dispatch_id IS NULL OR s.active_dispatch_id = $2
                  OR ($3 AND EXISTS (
                      SELECT 1 FROM task_dispatches cur
                       WHERE cur.id = s.active_dispatch_id
                         AND cur.kanban_card_id = inc.kanban_card_id
                         AND inc.created_at > cur.created_at)), FALSE)
           FROM sessions s LEFT JOIN task_dispatches inc ON inc.id = $2
          WHERE s.id = $1",
    )
    .bind(session_id)
    .bind(reported)
    .bind(!release)
    .fetch_one(&mut **tx)
    .await
    .map_err(database_error)?;
    if may_take {
        return Ok(SlotDecision::Write(reported));
    }
    tracing::warn!(
        session_id,
        dispatch_id = reported,
        card_id = card.as_deref(),
        current_dispatch_id = current.as_deref(),
        status,
        reason = if release {
            "stale_release"
        } else {
            "not_current_dispatch"
        },
        "session hook left the row to its current active dispatch"
    );
    Ok(SlotDecision::SkipRow)
}

/// Whether the locked row still satisfies the actor, terminal/alias nonce and retired-revival
/// predicates of the hook UPDATE, so a skipped report keeps the fenced-write 409 contract.
pub(super) async fn fence_still_matches(
    tx: &mut Transaction<'_, Postgres>,
    session_id: i64,
    status: &str,
    turn_start_nonce: Option<&str>,
    expected_actor: Option<(Option<&str>, Option<&str>)>,
    expected_terminal_nonce: Option<&str>,
) -> Result<bool, HookSessionUpsertError> {
    sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = $1
            AND (NOT $2 OR (active_turn_nonce IS NOT DISTINCT FROM $3
                            AND status IS NOT DISTINCT FROM $4))
            AND (NOT $5 OR active_turn_nonce IS NOT DISTINCT FROM $6)
            AND NOT (lower($7) = 'turn_active' AND ",
        retired_inactive_row!(),
        " AND ($8::TEXT IS NULL OR $8 IS NOT DISTINCT FROM active_turn_nonce)))"
    ))
    .bind(session_id)
    .bind(expected_actor.is_some())
    .bind(expected_actor.and_then(|(_, nonce)| nonce))
    .bind(expected_actor.and_then(|(status, _)| status))
    .bind(expected_terminal_nonce.is_some())
    .bind(expected_terminal_nonce)
    .bind(status)
    .bind(turn_start_nonce)
    .fetch_one(&mut **tx)
    .await
    .map_err(database_error)
}

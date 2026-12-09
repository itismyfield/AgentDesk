use sqlx::{PgPool, Postgres, Row, Transaction};

use crate::db::automation_candidates::{MAX_ITERATIONS, ensure_one_card_row_affected};
use crate::domain::automation_contract::PIPELINE_STAGE_ID;

/// Load the card's metadata JSON and extract the program contract.
pub async fn load_card_program_pg(
    pool: &PgPool,
    card_id: &str,
) -> Result<Option<serde_json::Value>, String> {
    let metadata_raw: Option<String> = sqlx::query_scalar(
        "SELECT metadata::text FROM kanban_cards WHERE id = $1 AND pipeline_stage_id = $2",
    )
    .bind(card_id)
    .bind(PIPELINE_STAGE_ID)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load card metadata: {error}"))?
    .flatten();

    let program = metadata_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|meta| meta.get("program").cloned());

    Ok(program)
}

/// Load the card's status and program contract only when the candidate is still executable.
pub async fn load_active_card_program_pg(
    pool: &PgPool,
    card_id: &str,
) -> Result<Option<(String, serde_json::Value)>, String> {
    let row = sqlx::query(
        r#"
        SELECT status, metadata::text AS metadata
        FROM kanban_cards
        WHERE id = $1
          AND pipeline_stage_id = $2
        "#,
    )
    .bind(card_id)
    .bind(PIPELINE_STAGE_ID)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load active card metadata: {error}"))?;

    let Some(row) = row else { return Ok(None) };
    let status: String = row
        .try_get("status")
        .map_err(|error| format!("decode card status: {error}"))?;
    let metadata_raw: Option<String> = row.try_get("metadata").unwrap_or(None);
    let program = metadata_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|meta| meta.get("program").cloned());

    let Some(program) = program else {
        return Ok(None);
    };
    Ok(Some((status, program)))
}

pub async fn load_card_program_for_update_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    card_id: &str,
) -> Result<Option<(String, serde_json::Value)>, String> {
    let row = sqlx::query(
        r#"
        SELECT status, metadata::text AS metadata
        FROM kanban_cards
        WHERE id = $1
          AND pipeline_stage_id = $2
        FOR UPDATE
        "#,
    )
    .bind(card_id)
    .bind(PIPELINE_STAGE_ID)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| format!("lock active card metadata: {error}"))?;

    let Some(row) = row else { return Ok(None) };
    let status: String = row
        .try_get("status")
        .map_err(|error| format!("decode locked card status: {error}"))?;
    let metadata_raw: Option<String> = row.try_get("metadata").unwrap_or(None);
    let program = metadata_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|meta| meta.get("program").cloned());

    let Some(program) = program else {
        return Ok(None);
    };
    Ok(Some((status, program)))
}

pub(super) fn is_active_iteration_status(status: &str) -> bool {
    matches!(status, "ready" | "requested" | "in_progress")
}

pub(super) fn program_current_iteration(program: &serde_json::Value) -> i32 {
    program
        .get("current_iteration")
        .and_then(|v| v.as_i64())
        .filter(|value| *value >= 0)
        .and_then(|value| i32::try_from(value).ok())
        .unwrap_or(0)
}

pub(super) fn program_iteration_budget(program: &serde_json::Value) -> i32 {
    program
        .get("iteration_budget")
        .and_then(|v| v.as_i64())
        .unwrap_or(MAX_ITERATIONS as i64)
        .clamp(1, MAX_ITERATIONS as i64) as i32
}

/// Approve a card for final application (manual_review gate).
pub async fn approve_candidate_card_pg(pool: &PgPool, card_id: &str) -> Result<(), String> {
    let result = sqlx::query(
        r#"UPDATE kanban_cards
           SET review_status = 'approved',
               updated_at    = NOW()
           WHERE id = $1
             AND pipeline_stage_id = $2"#,
    )
    .bind(card_id)
    .bind(PIPELINE_STAGE_ID)
    .execute(pool)
    .await
    .map_err(|error| format!("approve candidate card: {error}"))?;
    ensure_one_card_row_affected(result.rows_affected(), "approve candidate card", card_id)?;
    Ok(())
}

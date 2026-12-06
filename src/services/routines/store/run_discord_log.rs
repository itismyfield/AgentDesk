//! Persist and read the Discord log state of a routine run.

use anyhow::{Error, Result};
use serde_json::Value;

#[cfg(any(test, feature = "test-support"))]
use super::RunDiscordLogFailure;
use super::{RoutineStore, RunDiscordLogState};

impl RoutineStore {
    pub async fn record_discord_log_result(
        &self,
        run_id: &str,
        status: &str,
        error: Option<&str>,
    ) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE routine_runs
            SET discord_log_status = CASE
                    WHEN discord_log_status = 'failed' AND $2 <> 'failed'
                    THEN discord_log_status
                    ELSE $2
                END,
                discord_log_error = CASE
                    WHEN discord_log_status = 'failed' AND $2 <> 'failed'
                    THEN discord_log_error
                    ELSE $3
                END,
                updated_at = NOW()
            WHERE id = $1
            "#,
        )
        .bind(run_id)
        .bind(status)
        .bind(error)
        .execute(&*self.pool)
        .await
        .map_err(|e| run_log_query_error("record routine discord log result", run_id, e))?;

        Ok(result.rows_affected() == 1)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn get_run_discord_log_failure(
        &self,
        run_id: &str,
    ) -> Result<Option<RunDiscordLogFailure>> {
        let state: Option<RunDiscordLogFailure> = sqlx::query_as(
            r#"
            SELECT discord_log_status AS status,
                   discord_log_error AS error
            FROM routine_runs
            WHERE id = $1
              AND discord_log_status = 'failed'
            "#,
        )
        .bind(run_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| run_log_query_error("load routine run discord log failure", run_id, e))?;
        Ok(state)
    }

    pub async fn record_run_discord_log_section(
        &self,
        run_id: &str,
        section_key: &str,
        section_text: &str,
    ) -> Result<RunDiscordLogState> {
        let mut tx = self.pool.begin().await?;
        let row: Option<(Option<String>, Value)> = sqlx::query_as(
            r#"
            SELECT discord_message_id, discord_log_sections
            FROM routine_runs
            WHERE id = $1
            FOR UPDATE
            "#,
        )
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| run_log_query_error("load routine run discord log state", run_id, e))?;

        let Some((message_id, sections)) = row else {
            return Err(Error::msg(
                ["routine run ", run_id, " not found for discord log"].concat(),
            ));
        };

        let mut object = sections.as_object().cloned().unwrap_or_default();
        object.insert(
            section_key.trim().to_string(),
            Value::String(section_text.to_string()),
        );
        let sections = Value::Object(object);

        sqlx::query(
            r#"
            UPDATE routine_runs
            SET discord_log_sections = $2,
                updated_at = NOW()
            WHERE id = $1
            "#,
        )
        .bind(run_id)
        .bind(&sections)
        .execute(&mut *tx)
        .await
        .map_err(|e| run_log_query_error("record routine run discord log section", run_id, e))?;

        tx.commit().await?;
        Ok(RunDiscordLogState {
            message_id,
            sections,
        })
    }

    pub async fn record_run_discord_message_id(
        &self,
        run_id: &str,
        message_id: &str,
    ) -> Result<bool> {
        let result = sqlx::query(
            r#"
            UPDATE routine_runs
            SET discord_message_id = $2,
                updated_at = NOW()
            WHERE id = $1
            "#,
        )
        .bind(run_id)
        .bind(message_id)
        .execute(&*self.pool)
        .await
        .map_err(|e| run_log_query_error("record routine run discord message id", run_id, e))?;

        Ok(result.rows_affected() == 1)
    }
}

fn run_log_query_error(operation: &str, run_id: &str, error: sqlx::Error) -> Error {
    Error::msg([operation, " ", run_id, ": ", &error.to_string()].concat())
}

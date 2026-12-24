//! Persist and read the Discord log state of a routine run.

use anyhow::{Result, anyhow, ensure};

use super::RoutineStore;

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
        .map_err(|e| anyhow!("record routine discord log result {run_id}: {e}"))?;

        Ok(result.rows_affected() == 1)
    }

    pub async fn record_run_discord_log_section(
        &self,
        run_id: &str,
        section_key: &str,
        section_text: &str,
    ) -> Result<()> {
        let result = sqlx::query(
            r#"
            UPDATE routine_runs
            SET discord_log_sections = CASE
                    WHEN jsonb_typeof(discord_log_sections) = 'object' THEN discord_log_sections
                    ELSE '{}'::jsonb
                END || jsonb_build_object($2::text, $3::text),
                updated_at = NOW()
            WHERE id = $1
            "#,
        )
        .bind(run_id)
        .bind(section_key.trim())
        .bind(section_text)
        .execute(&*self.pool)
        .await
        .map_err(|e| anyhow!("record routine run discord log section {run_id}: {e}"))?;
        ensure!(
            result.rows_affected() == 1,
            "routine run {run_id} not found for discord log"
        );
        Ok(())
    }
}

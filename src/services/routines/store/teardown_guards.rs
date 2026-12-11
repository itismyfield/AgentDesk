use anyhow::{Result, anyhow};

use super::RoutineStore;

impl RoutineStore {
    /// Only a run with its own `turn_id` owns a fresh agent session (#3006).
    /// Terminal script actions create separate runs with no turn, so they must
    /// not tear down a session based on an earlier run's history: an unrelated
    /// operator session may now be latest in the routine's Discord thread.
    pub async fn run_started_agent_turn(&self, run_id: &str) -> Result<bool> {
        let turn_id: Option<Option<String>> = sqlx::query_scalar(
            r#"
            SELECT turn_id
            FROM routine_runs
            WHERE id = $1
            "#,
        )
        .bind(run_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("check run agent turn {run_id}: {e}"))?;
        Ok(matches!(turn_id, Some(Some(_))))
    }

    /// Returns `true` when the routine has another `running` run besides the
    /// given (just-interrupted) run (#3022).
    ///
    /// The fresh-session reap runs only from boot recovery, before the routine
    /// tick loop starts, so a single instance has no concurrent claimer. This
    /// query is the defence-in-depth guard for a co-booting second instance
    /// whose tick loop is already claiming: because a fresh routine's tmux
    /// session name is deterministic for its log thread, a replacement run would
    /// reuse the same name on the same host, so reaping "the recovered run's
    /// owned session" could force-kill that live replacement turn. The reap is
    /// therefore skipped whenever another run for the routine is currently
    /// `running` — that run owns the deterministic session now, and the stale
    /// run's leftover (if any) is harmlessly replaced rather than killed.
    pub async fn routine_has_other_running_run(
        &self,
        routine_id: &str,
        excluded_run_id: &str,
    ) -> Result<bool> {
        let exists: Option<bool> = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1
                FROM routine_runs
                WHERE routine_id = $1
                  AND id <> $2
                  AND status = 'running'
            )
            "#,
        )
        .bind(routine_id)
        .bind(excluded_run_id)
        .fetch_optional(&*self.pool)
        .await
        .map_err(|e| anyhow!("check other running run for routine {routine_id}: {e}"))?;
        Ok(exists.unwrap_or(false))
    }
}

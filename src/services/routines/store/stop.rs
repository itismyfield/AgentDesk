use std::time::Duration;

use super::*;
use crate::db::postgres::PooledAdvisoryLock;

const ADMISSION_WAIT: Duration = Duration::from_secs(3);

macro_rules! stoppable {
    () => {
        "(status = 'enabled' OR (status = 'paused'
          AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired')
          AND (wake_on_check OR one_shot OR COALESCE(pause_reason, 'manual') <> 'manual')))"
    };
}

#[derive(Debug, PartialEq, Eq)]
pub enum RoutineStop {
    Stopped,
    AdmissionUnsettled,
    AlreadyEnded,
}

#[derive(Debug, sqlx::FromRow)]
pub struct AutomationRow {
    pub id: String,
    pub name: String,
    pub agent_id: Option<String>,
    pub provider: Option<String>,
    pub script_ref: Option<String>,
    pub status: String,
    pub pause_reason: Option<String>,
    pub wake_on_check: bool,
    pub one_shot: bool,
    pub next_due_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub requester_user_id: Option<String>,
    pub requester_agent_id: Option<String>,
    pub check_input: Option<Value>,
    pub stoppable: bool,
    pub last_result: Option<String>,
    pub run_status: Option<String>,
    pub run_action: Option<String>,
    pub run_reason: Option<String>,
    pub user_stopped_until: Option<DateTime<Utc>>,
}

impl RoutineStore {
    pub async fn automation_rows(
        &self,
        id: Option<&str>,
        include_ended: bool,
    ) -> Result<Vec<AutomationRow>> {
        Ok(sqlx::query_as(concat!(
            "SELECT r.*, run.status AS run_status, run.action AS run_action,
                    run.result_json->>'reason' AS run_reason, ", rest_until!(), " AS user_stopped_until
             FROM (SELECT id, name, agent_id, provider, script_ref, status, pause_reason, wake_on_check,
                          one_shot, next_due_at, expires_at, requester_user_id, requester_agent_id,
                          runner #> '{$adk,check_input}' AS check_input, last_result, created_at, ",
            stoppable!(),
            " AS stoppable FROM routines
                   WHERE CASE WHEN $1::text IS NULL
                         THEN $2 OR (status <> 'detached'
                              AND COALESCE(pause_reason, '') NOT IN ('completed', 'expired'))
                         ELSE id = $1 END) r
             LEFT JOIN LATERAL (SELECT status, action, result_json FROM routine_runs
                                WHERE routine_id = r.id ORDER BY started_at DESC LIMIT 1) run ON TRUE
             ORDER BY r.created_at, r.id"
        ))
        .bind(id)
        .bind(include_ended)
        .fetch_all(self.pool())
        .await?)
    }

    pub async fn requester(&self, id: &str) -> Result<Option<RoutineRequester>> {
        Ok(sqlx::query_as(
            "SELECT requester_user_id AS user_id, requester_agent_id AS agent_id,
                    requester_channel_id AS channel_id FROM routines WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?)
    }

    pub async fn stop_routine(&self, id: &str) -> Result<RoutineStop> {
        for _ in 0..3 {
            let mut tx = self.pool.begin().await?;
            let current: Option<Option<String>> = sqlx::query_scalar(concat!(
                "SELECT in_flight_run_id FROM routines WHERE id = $1 AND ",
                stoppable!()
            ))
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(run) = current else {
                return self.admission_settled(id, RoutineStop::AlreadyEnded).await;
            };
            sqlx::query(
                "UPDATE routine_runs
                 SET status = 'skipped', action = COALESCE(NULLIF(action, 'pause'), 'skip'),
                     result_json = jsonb_build_object('reason', 'stopped'::text),
                     finished_at = NOW(), updated_at = NOW(), lease_expires_at = NULL,
                     next_retry_at = NULL, screen_state = NULL, screen_ref = NULL,
                     screen_expires_at = NULL, screen_checkpoint = NULL, screen_quiet_until = NULL
                 WHERE id = $1 AND status IN ('running', 'paused')",
            )
            .bind(&run)
            .execute(&mut *tx)
            .await?;
            let stopped = sqlx::query(concat!(
                "UPDATE routines
                 SET status = CASE WHEN wake_on_check OR one_shot THEN 'detached' ELSE 'paused' END,
                     pause_reason = CASE WHEN wake_on_check OR one_shot THEN pause_reason
                                         ELSE 'manual' END,
                     next_due_at = CASE WHEN wake_on_check OR one_shot THEN NULL
                                        ELSE next_due_at END,
                     in_flight_run_id = NULL, last_result = 'stopped', updated_at = NOW()
                 WHERE id = $1 AND in_flight_run_id IS NOT DISTINCT FROM $2 AND ",
                stoppable!()
            ))
            .bind(id)
            .bind(&run)
            .execute(&mut *tx)
            .await?;
            if stopped.rows_affected() == 0 {
                tx.rollback().await?;
                continue;
            }
            tx.commit().await?;
            return self.admission_settled(id, RoutineStop::Stopped).await;
        }
        Err(anyhow!("routine {id} kept changing while it was stopped"))
    }

    async fn admission_settled(&self, id: &str, stop: RoutineStop) -> Result<RoutineStop> {
        let stopped: Option<(String, bool, Option<String>)> = sqlx::query_as(
            "SELECT id, COALESCE(run_spec->>'one_shot' = 'true', FALSE), run_spec->>'input_origin' FROM routine_runs
             WHERE routine_id = $1 AND result_json->>'reason' = 'stopped'
             ORDER BY started_at DESC LIMIT 1",
        )
        .bind(id)
        .fetch_optional(self.pool())
        .await?;
        let Some((run, one_shot, pinned)) = stopped else {
            return Ok(stop);
        };
        let origin = pinned.unwrap_or_else(|| routine_input_origin(id, &run, one_shot, None));
        let settled = async {
            let lock = PooledAdvisoryLock::acquire(self.pool(), INPUT_LOCK, &origin).await?;
            lock.unlock().await
        };
        Ok(match tokio::time::timeout(ADMISSION_WAIT, settled).await {
            Ok(Ok(())) => stop,
            _ => RoutineStop::AdmissionUnsettled,
        })
    }
}

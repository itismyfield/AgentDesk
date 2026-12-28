use super::*;
use crate::services::platform::resolve_self_instance_id_without_config as node;

pub const INPUT_LOCK: &str = "routine_input";

pub(super) fn routine_input_origin(routine: &str, run: &str, one_shot: bool) -> String {
    if one_shot {
        format!("routine:{routine}:once")
    } else {
        format!("routine:{routine}:run:{run}")
    }
}

impl RoutineStore {
    pub(in crate::services::routines) async fn input_origin(
        &self,
        claimed: &ClaimedRoutineRun,
        provider: &str,
        parent: u64,
        channel: u64,
    ) -> Result<(String, bool)> {
        let spec = self.run_spec(&claimed.run_id).await?;
        let one_shot = spec["one_shot"] == true;
        let origin = routine_input_origin(&claimed.routine_id, &claimed.run_id, one_shot);
        if !one_shot {
            return Ok((origin, one_shot));
        }
        let mut location = json!({"node":node(),"input_provider":provider,"input_channel_id":parent,"input_origin":origin});
        if channel != parent {
            location["input_thread_id"] = json!(channel);
        }
        let pinned = sqlx::query("UPDATE routine_runs SET run_spec = run_spec || $2::jsonb
            WHERE id=$1 AND status='running' AND action='agent' AND lease_expires_at > clock_timestamp()")
            .bind(&claimed.run_id).bind(location).execute(self.pool()).await?;
        anyhow::ensure!(pinned.rows_affected() == 1, "lost routine input claim");
        Ok((origin, one_shot))
    }

    pub(in crate::services::routines) async fn interrupted_input(
        &self,
        claimed: &ClaimedRoutineRun,
    ) -> Result<Option<(String, String)>> {
        let prior: Option<(String,String)> = sqlx::query_as(
            "SELECT id, run_spec->>'node' FROM routine_runs WHERE routine_id=$1 AND status='interrupted'
             AND action='agent' AND run_spec ? 'input_origin' ORDER BY started_at DESC LIMIT 1")
            .bind(&claimed.routine_id).fetch_optional(self.pool()).await?;
        Ok(prior)
    }

    pub(in crate::services::routines) async fn skip_input(
        &self,
        claimed: &ClaimedRoutineRun,
        reserved: bool,
        reason: &str,
        preserve_due: bool,
    ) -> Result<CloseOutcome> {
        self.close_run_guarded(
            &claimed.run_id,
            CloseRun {
                run_status: "skipped",
                action: Some("skip"),
                result_json: Some(json!({"reason":reason})),
                last_result: Some(reason),
                preserve_due,
                ..Default::default()
            },
            Some(reserved),
            false,
        )
        .await
    }
}

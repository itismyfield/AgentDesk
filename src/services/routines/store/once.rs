use super::*;
use crate::services::platform::resolve_self_instance_id_without_config as node;
use crate::services::routines::provider_choice::RunAi;

pub const INPUT_LOCK: &str = "routine_input";

pub(super) fn routine_input_origin(routine: &str, run: &str, one_shot: bool) -> String {
    if one_shot {
        format!("routine:{routine}:once")
    } else {
        format!("routine:{routine}:run:{run}")
    }
}

pub async fn bind_run_turn(pool: &PgPool, origin: &str, turn_id: &str) -> sqlx::Result<()> {
    let Some(origin) = origin.strip_prefix("routine:") else {
        return Ok(());
    };
    let (routine, run) = match origin.split_once(":run:") {
        Some((_, run)) => (None, Some(run)),
        None => (origin.strip_suffix(":once"), None),
    };
    sqlx::query(
        "UPDATE routine_runs SET turn_id = $3 WHERE status = 'running'
         AND id = COALESCE($1, (SELECT in_flight_run_id FROM routines WHERE id = $2))",
    )
    .bind(run)
    .bind(routine)
    .bind(turn_id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn run_ai_for_turn(pool: &PgPool, turn_id: &str) -> Result<Option<RunAi>> {
    let ai: Option<Option<Value>> = sqlx::query_scalar(
        "SELECT run_spec->'ai' FROM routine_runs WHERE turn_id = $1
         ORDER BY started_at DESC LIMIT 1",
    )
    .bind(turn_id)
    .fetch_optional(pool)
    .await?;
    Ok(ai.flatten().map(serde_json::from_value).transpose()?)
}

impl RoutineStore {
    pub(in crate::services::routines) async fn input_origin(
        &self,
        claimed: &ClaimedRoutineRun,
        provider: &str,
        parent: u64,
        channel: u64,
    ) -> Result<String> {
        let spec = self.run_spec(&claimed.run_id).await?;
        let one_shot = spec["one_shot"] == true;
        let origin = routine_input_origin(&claimed.routine_id, &claimed.run_id, one_shot);
        if !one_shot {
            return Ok(origin);
        }
        let mut location = json!({"node":node(),"input_provider":provider,"input_channel_id":parent,"input_origin":origin});
        if channel != parent {
            location["input_thread_id"] = json!(channel);
        }
        let pinned = sqlx::query("UPDATE routine_runs SET run_spec = run_spec || $2::jsonb
            WHERE id=$1 AND status='running' AND action='agent' AND lease_expires_at > clock_timestamp()")
            .bind(&claimed.run_id).bind(location).execute(self.pool()).await?;
        anyhow::ensure!(pinned.rows_affected() == 1, "lost routine input claim");
        Ok(origin)
    }

    pub(in crate::services::routines) async fn chosen_run_ai(
        &self,
        run_id: &str,
    ) -> Result<Option<RunAi>> {
        let chosen: Option<Value> = sqlx::query_scalar(
            "SELECT COALESCE(rr.run_spec->'ai', (
                 SELECT CASE WHEN p.status = 'interrupted' AND p.run_spec->'ai'->>'mode' = 'auto'
                              AND p.run_spec->>'scheduled_for' = rr.run_spec->>'scheduled_for'
                             THEN p.run_spec->'ai' END
                 FROM routine_runs p WHERE p.routine_id = rr.routine_id AND p.id <> rr.id
                 ORDER BY p.started_at DESC, p.created_at DESC LIMIT 1))
             FROM routine_runs rr WHERE rr.id = $1",
        )
        .bind(run_id)
        .fetch_one(self.pool())
        .await?;
        Ok(chosen.map(serde_json::from_value).transpose()?)
    }

    pub(in crate::services::routines) async fn pin_run_ai(
        &self,
        run_id: &str,
        ai: &RunAi,
    ) -> Result<RunAi> {
        let pinned: Option<Value> = sqlx::query_scalar(
            "UPDATE routine_runs SET run_spec = jsonb_build_object('ai', $2::jsonb) || run_spec
             WHERE id = $1 AND status = 'running' RETURNING run_spec->'ai'",
        )
        .bind(run_id)
        .bind(serde_json::to_value(ai)?)
        .fetch_optional(self.pool())
        .await?;
        let pinned = pinned.ok_or_else(|| anyhow!("lost routine run claim"))?;
        Ok(serde_json::from_value(pinned)?)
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

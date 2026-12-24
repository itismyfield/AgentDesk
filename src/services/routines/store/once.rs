use super::*;
use crate::services::cluster::node_registry::resolve_self_instance_id_without_config as node;
use crate::services::routines::{discord_port::RoutineBotHttpPort, runtime::RoutineRunOutcome};
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, resolve_forward_target, trusted_request,
};

impl RoutineStore {
    pub(in crate::services::routines) async fn input_origin(
        &self,
        claimed: &ClaimedRoutineRun,
        provider: &str,
        parent: u64,
        channel: u64,
    ) -> Result<String> {
        let spec = self.run_spec(&claimed.run_id).await?;
        if spec["one_shot"] != true {
            return Ok(format!(
                "routine:{}:run:{}",
                claimed.routine_id, claimed.run_id
            ));
        }
        let origin = format!("routine:{}:once", claimed.routine_id);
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

    pub async fn local_watch_receipt(
        &self,
        run: &str,
        bot: &dyn RoutineBotHttpPort,
    ) -> Result<bool> {
        let spec = self.run_spec(run).await?;
        anyhow::ensure!(spec["node"] == node(), "wrong watch node");
        let provider = spec["input_provider"]
            .as_str()
            .ok_or_else(|| anyhow!("missing provider"))?;
        let channel = spec["input_thread_id"]
            .as_u64()
            .or_else(|| spec["input_channel_id"].as_u64())
            .ok_or_else(|| anyhow!("missing channel"))?;
        let origin = spec["input_origin"]
            .as_str()
            .ok_or_else(|| anyhow!("missing origin"))?;
        bot.previous_input(self.pool(), provider, channel, origin)
            .await
    }

    async fn previous_receipt(
        &self,
        run: &str,
        owner: &str,
        bot: Option<&dyn RoutineBotHttpPort>,
    ) -> Result<bool> {
        if owner == node() {
            return self
                .local_watch_receipt(run, bot.ok_or_else(|| anyhow!("input unavailable"))?)
                .await;
        }
        let ctx = ForwardCallerContext::from_live_globals(Some(self.pool().clone()));
        let ForwardResolution::Forward(target) =
            resolve_forward_target(&ctx, Some(owner), self.pool()).await
        else {
            anyhow::bail!("previous node unavailable")
        };
        let path = format!("/api/routines/runs/{run}/receipt");
        let response = trusted_request(&ctx, &target, reqwest::Method::GET, &path)
            .map_err(|_| anyhow!("watch receipt request unavailable"))?
            .send()
            .await?
            .error_for_status()?;
        Ok(response.json::<bool>().await?)
    }

    pub(in crate::services::routines) async fn recover_once(
        &self,
        claimed: &ClaimedRoutineRun,
        bot: Option<&dyn RoutineBotHttpPort>,
    ) -> Result<Option<RoutineRunOutcome>> {
        let prior: Option<(String,String)> = sqlx::query_as(
            "SELECT id, run_spec->>'node' FROM routine_runs WHERE routine_id=$1 AND status='interrupted'
             AND action='agent' AND run_spec ? 'input_origin' ORDER BY started_at DESC LIMIT 1")
            .bind(&claimed.routine_id).fetch_optional(self.pool()).await?;
        let Some((run, owner)) = prior else {
            return Ok(None);
        };
        let receipt = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            self.previous_receipt(&run, &owner, bot),
        )
        .await;
        let (action, status, result) = match receipt {
            Ok(Ok(false)) => return Ok(None),
            Ok(Ok(true)) => {
                let result = json!({"reason":"input_enqueued","recovered_run":run});
                if !self.claim_agent_input(&claimed.run_id).await? {
                    let rejected = self.reject_input(claimed, false).await?;
                    anyhow::ensure!(rejected.is_some(), "lost recovery claim");
                    return Ok(rejected);
                }
                let closed = self
                    .complete_agent_input(&claimed.run_id, result.clone(), None, None)
                    .await?;
                anyhow::ensure!(closed == CloseOutcome::Closed, "lost recovery claim");
                ("agent", "succeeded", result)
            }
            _ => {
                let result = json!({"reason":"delivery_unconfirmed"});
                let closed = self
                    .close_run_guarded(
                        &claimed.run_id,
                        CloseRun {
                            run_status: "skipped",
                            action: Some("skip"),
                            result_json: Some(result.clone()),
                            last_result: Some("delivery_unconfirmed"),
                            ..Default::default()
                        },
                        Some(false),
                        false,
                    )
                    .await?;
                match closed {
                    CloseOutcome::Closed => ("skip", "skipped", result),
                    CloseOutcome::Expired => ("skip", "skipped", json!({"reason":"expired"})),
                    CloseOutcome::Unchanged => anyhow::bail!("lost recovery claim"),
                }
            }
        };
        Ok(Some(outcome(claimed, action, status, result)))
    }

    pub(in crate::services::routines) async fn reject_input(
        &self,
        claimed: &ClaimedRoutineRun,
        reserved: bool,
    ) -> Result<Option<RoutineRunOutcome>> {
        let mut result = json!({"reason":"stopped"});
        match self
            .close_run_guarded(
                &claimed.run_id,
                CloseRun {
                    run_status: "skipped",
                    action: Some("skip"),
                    result_json: Some(result.clone()),
                    last_result: Some("stopped"),
                    preserve_due: true,
                    ..Default::default()
                },
                Some(reserved),
                false,
            )
            .await?
        {
            CloseOutcome::Unchanged => return Ok(None),
            CloseOutcome::Expired => result["reason"] = json!("expired"),
            CloseOutcome::Closed => {}
        }
        Ok(Some(outcome(claimed, "skip", "skipped", result)))
    }
}

fn outcome(
    claimed: &ClaimedRoutineRun,
    action: &str,
    status: &str,
    result: Value,
) -> RoutineRunOutcome {
    RoutineRunOutcome {
        run_id: claimed.run_id.clone(),
        routine_id: claimed.routine_id.clone(),
        script_ref: claimed.script_ref.clone(),
        action: action.into(),
        status: status.into(),
        result_json: Some(result),
        error: None,
    }
}

//! Census runs publish their native verdict once; all diagnostic detail stays in result_json.
use super::*;

fn render(outcome: &RoutineRunOutcome) -> String {
    let report = outcome.result_json.as_ref().unwrap_or(&Value::Null);
    let verdict = if outcome.status == "succeeded" {
        match report["stage1"].as_str() {
            Some(value @ ("PASS" | "FAIL" | "INCONCLUSIVE" | "NO_TRAFFIC" | "NO_TUI_BINDING")) => {
                value
            }
            _ => "INCONCLUSIVE",
        }
    } else {
        "INCONCLUSIVE"
    };
    let hosts = report["hosts"].as_object();
    let count = |index: usize, field: &str| {
        let Some(host) = hosts.and_then(|rows| rows.values().nth(index)) else {
            return "?".to_owned();
        };
        if host["status"] == "NO_TUI_BINDING" {
            return "N/A".to_owned();
        }
        let value = &host[field];
        value
            .as_u64()
            .or_else(|| {
                // QuickJS returns floats; keep only exactly representable whole counts.
                let number = value.as_f64()?;
                ((0.0..=9_007_199_254_740_991.0).contains(&number) && number.fract() == 0.0)
                    .then_some(number as u64)
            })
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".into())
    };
    format!(
        "Legacy body census {verdict} | TUI turns A={}/10 B={}/10 | restarts A={}/1 B={}/1 | O ACK A={} B={} | complete={}",
        count(0, "tui_turns"),
        count(1, "tui_turns"),
        count(0, "restarts"),
        count(1, "restarts"),
        count(0, "o_ack"),
        count(1, "o_ack"),
        report["complete"] == true
    )
}

impl RoutineDiscordLogger {
    pub(super) async fn log_census_outcome(
        &self,
        store: &RoutineStore,
        routine: &RoutineRecord,
        outcome: &RoutineRunOutcome,
    ) -> RoutineDiscordLogStatus {
        let content = render(outcome);
        let state = match store
            .record_run_discord_log_section(&outcome.run_id, "public_result", &content)
            .await
        {
            Ok(state) => state,
            Err(error) => return RoutineDiscordLogStatus::failed(error),
        };
        let thread = self.run_thread_target(store, routine, &outcome.run_id);
        let (thread_store, saved_thread) = match thread.await {
            Ok(thread) => thread,
            Err(error) => return RoutineDiscordLogStatus::failed(error),
        };
        let target = match self
            .resolve_routine_log_target(
                thread_store,
                &routine.id,
                &routine.name,
                routine.agent_id.as_deref(),
                saved_thread,
            )
            .await
        {
            Ok(Some(target)) => target,
            Ok(None) => return RoutineDiscordLogStatus::skipped(),
            Err(error) => return RoutineDiscordLogStatus::failed(error),
        };
        match self
            .send_or_edit_run_log(&target, state.message_id.as_deref(), &content)
            .await
        {
            Ok(id) => match store
                .record_run_discord_message_id(&outcome.run_id, &id)
                .await
            {
                Ok(_) => RoutineDiscordLogStatus::ok(),
                Err(error) => RoutineDiscordLogStatus::failed(error),
            },
            Err(error) => RoutineDiscordLogStatus::failed(error),
        }
    }
}

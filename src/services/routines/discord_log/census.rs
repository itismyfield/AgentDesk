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
    let hosts: Vec<_> = report["hosts"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(id, _)| id.as_str())
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 100
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .take(2)
        .collect();
    let count = |host: &Value, field: &str| {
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
    let metric = |field, denominator| {
        hosts
            .iter()
            .map(|id| format!("{id}={}{denominator}", count(&report["hosts"][*id], field)))
            .collect::<Vec<_>>()
            .join(" ")
    };
    if hosts.is_empty() {
        return format!("Legacy body census {verdict} | no selected hosts | complete=false");
    }
    format!(
        "Legacy body census {verdict} | TUI turns {} | restarts {} | O ACK {} | complete={}",
        metric("tui_turns", "/10"),
        metric("restarts", "/1"),
        metric("o_ack", ""),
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

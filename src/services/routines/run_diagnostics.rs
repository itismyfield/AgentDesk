pub(super) mod formatting;
use super::runtime::RoutineRunOutcome;
use super::store::{ClaimedRoutineRun, RoutineStore};
use super::text::compact_multiline;
use formatting::*;
use serde_json::Value;
async fn record(store: &RoutineStore, run_id: &str, key: &str, text: &str) {
    let (status, warning) = match store
        .record_run_discord_log_section(run_id, key, text)
        .await
    {
        Ok(_) => ("stored", None),
        Err(error) => {
            tracing::warn!(run_id, key, %error, "routine diagnostic storage failed");
            ("failed", Some("routine_diagnostics_store_failed"))
        }
    };
    if let Err(error) = store
        .record_discord_log_result(run_id, status, warning)
        .await
    {
        tracing::warn!(run_id, %error, "routine diagnostic status storage failed");
    }
}

pub enum RunEntryPath {
    Scheduled,
    Manual,
    Hook,
}

impl RunEntryPath {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::Hook => "hook",
        }
    }

    pub fn record_unavailable(&self, routine_id: &str, reason: &str) {
        let disposition = match self {
            Self::Scheduled => "waiting",
            Self::Manual | Self::Hook => "rejected",
        };
        tracing::info!(target: "agentdesk::server", %routine_id, entry_path = %self.as_str(), %reason, %disposition, "routine placement disposition");
    }
}

pub async fn started(
    store: &RoutineStore,
    claimed: &ClaimedRoutineRun,
    entry_path: RunEntryPath,
    instance_id: Option<&str>,
) {
    let entry_path = entry_path.as_str();
    let instance_id = instance_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or("unknown");
    let script = script_ref_for_message(&claimed.script_ref, 120);
    let mut section = run_section(
        "예약 작업 실행 시작",
        &claimed.name,
        &claimed.run_id,
        &format!("script: {script}"),
    );
    section.push_str(&format!(
        "\nrun_id: {}\nentry_path: {entry_path}\ninstance_id: {instance_id}",
        claimed.run_id,
    ));
    record(store, &claimed.run_id, "started", &section).await;
}

pub async fn inputs(
    store: &RoutineStore,
    claimed: &ClaimedRoutineRun,
    observations: usize,
    inventory: usize,
    checkpoint: Option<&Value>,
    trigger: Option<&Value>,
) {
    let checkpoint = checkpoint
        .map(checkpoint_state_summary)
        .unwrap_or_else(|| "없음".to_owned());
    let mut inputs = run_section(
        "예약 작업 JS 처리 준비",
        &claimed.name,
        &claimed.run_id,
        &format!("observations: {observations}\ninventory: {inventory}\ncheckpoint: {checkpoint}"),
    );
    if let Some(trigger) = trigger {
        let source = trigger["source"].as_str().unwrap_or_default();
        let status = trigger["status"].as_str().unwrap_or("received");
        inputs.push_str(&format!("\ntrigger: {source} ({status})"));
    }
    record(store, &claimed.run_id, "js_inputs", &inputs).await
}

pub async fn action(
    store: &RoutineStore,
    claimed: &ClaimedRoutineRun,
    action: &str,
    summary: Option<&str>,
    prompt: Option<&str>,
    checkpoint_update: bool,
) {
    let checkpoint = if checkpoint_update {
        "있음"
    } else {
        "없음"
    };
    let mut details = format!("action: \"{action}\"\ncheckpoint: {checkpoint}");
    if let Some(summary) = nonempty(summary) {
        details.push_str(&format!(
            "\n\n[요약]\njs: {}",
            compact_multiline(summary, 600)
        ));
    }
    if let Some(prompt) = nonempty(prompt) {
        details.push_str(&format!(
            "\n\n[프롬프트]\nagent: {}",
            compact_multiline(prompt, 900)
        ));
    }
    let section = run_section(
        "예약 작업 JS 처리 결과",
        &claimed.name,
        &claimed.run_id,
        &details,
    );
    record(store, &claimed.run_id, "js_action", &section).await
}

pub async fn outcome(store: &RoutineStore, outcome: &RoutineRunOutcome) {
    let routine = match store.get_routine(&outcome.routine_id).await {
        Ok(Some(routine)) => routine,
        other => {
            tracing::warn!(run_id = %outcome.run_id, ?other, "routine diagnostic context unavailable");
            let _ = store
                .record_discord_log_result(
                    &outcome.run_id,
                    "failed",
                    Some("routine_diagnostics_context_unavailable"),
                )
                .await;
            return;
        }
    };
    let mut section = run_outcome_section(&routine, outcome, None);
    if outcome.status == "deferred"
        && let Some(reason) = outcome
            .result_json
            .as_ref()
            .and_then(|result| result.get("deferred_reason"))
            .and_then(Value::as_str)
    {
        section.push_str(&format!("\ndeferred_reason: {reason}"));
    }
    record(store, &outcome.run_id, "outcome", &section).await;
}

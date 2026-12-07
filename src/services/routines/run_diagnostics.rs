//! Run history is recorded independently of Discord delivery and agent availability.
pub(super) mod formatting;
use super::runtime::RoutineRunOutcome;
use super::store::{ClaimedRoutineRun, RoutineStore};
use formatting::*;
use serde_json::{Value, json};
use std::time::Duration;

/// The latest observation at each boundary, retained as history after the turn advances.
pub enum AgentObservation {
    Host {
        standing: &'static str,
        host: &'static str,
        refusal: Option<&'static str>,
    },
    Wait(&'static str),
}

/// A diagnostic write is bounded and cannot retarget or renew the run's lease.
pub async fn observe_agent_start(
    pool: Option<&sqlx::PgPool>,
    metadata: Option<&Value>,
    turn_id: &str,
    observation: AgentObservation,
) {
    let Some((pool, metadata)) = pool.zip(metadata) else {
        return;
    };
    let Some((routine_id, run_id)) = metadata["routine_id"]
        .as_str()
        .zip(metadata["routine_run_id"].as_str())
    else {
        return;
    };
    let (key, sample) = match observation {
        AgentObservation::Host {
            standing,
            host,
            refusal,
        } => (
            "last_agent_host",
            json!({"turn_id": turn_id, "standing": standing, "host": host, "refusal": refusal}),
        ),
        AgentObservation::Wait(reason) => (
            "last_agent_wait",
            json!({"turn_id": turn_id, "reason": reason}),
        ),
    };
    let write = sqlx::query(
        "UPDATE routine_runs
         SET discord_log_sections = discord_log_sections || jsonb_build_object($4::text, $5::jsonb)
         WHERE id = $1 AND routine_id = $2 AND turn_id = $3 AND status = 'running'
           AND (discord_log_sections -> $4::text) IS DISTINCT FROM $5::jsonb",
    )
    .bind(run_id)
    .bind(routine_id)
    .bind(turn_id)
    .bind(key)
    .bind(sample)
    .execute(pool);
    match tokio::time::timeout(Duration::from_secs(1), write).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            tracing::warn!(run_id, turn_id, %error, "routine agent diagnostic storage failed")
        }
        Err(_) => tracing::warn!(
            run_id,
            turn_id,
            "routine agent diagnostic storage timed out"
        ),
    }
}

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

pub async fn started(
    store: &RoutineStore,
    claimed: &ClaimedRoutineRun,
    entry_path: RunEntryPath,
    instance_id: Option<&str>,
) {
    let entry_path = match entry_path {
        RunEntryPath::Scheduled => "scheduled",
        RunEntryPath::Manual => "manual",
        RunEntryPath::Hook => "hook",
    };
    let instance_id = instance_id
        .filter(|id| !id.trim().is_empty())
        .unwrap_or("unknown");
    let mut section = run_started_section(claimed);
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
    let mut inputs = run_js_inputs_section(claimed, observations, inventory, checkpoint);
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
    record(
        store,
        &claimed.run_id,
        "js_action",
        &run_js_action_section(claimed, action, summary, prompt, checkpoint_update),
    )
    .await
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

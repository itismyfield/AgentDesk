use super::*;

/// Launch metadata key the headless turn start reads to isolate the run from its channel.
const RUN_MODE_KEY: &str = "routine_run_mode";

/// Whether `run_id` was claimed as headless. The claim snapshot decides, not the live routine,
/// and an unreadable snapshot fails the start instead of taking another surface.
pub(super) async fn headless(store: &RoutineStore, run_id: &str) -> Result<bool> {
    Ok(store.run_execution_mode(run_id).await?.as_deref() == Some("headless"))
}

pub(super) fn mark_thread(metadata: &mut Value) {
    metadata[RUN_MODE_KEY] = json!("thread");
}

/// Marks the launch so its turn is isolated from the channel session and posts no body.
pub(super) fn mark_headless(metadata: &mut Value) {
    metadata[RUN_MODE_KEY] = json!("headless");
    metadata["silent"] = json!(true);
}

pub(super) fn unavailable(run: &RunningAgentRoutineRun) -> bool {
    let spec = run.run_spec.as_ref().unwrap_or(&Value::Null);
    let result = run.result_json.as_ref().unwrap_or(&Value::Null);
    if retired_target(spec)
        || retired_target(result)
        || run
            .attempts
            .as_array()
            .is_some_and(|attempts| attempts.iter().any(retired_target))
    {
        return true;
    }
    let bound = spec["channel_targets_only"] == true
        || result["channel_targets_only"] == true
        || matches!(
            spec["execution_mode"].as_str(),
            Some("headless" | "thread" | "channel")
        );
    let deferred_channel =
        result["status"] == "deferred" && result.get("dm_user_id") == Some(&Value::Null);
    !bound && (run.retry_count > 0 || (run.turn_id.is_none() && !deferred_channel))
}

//! Placement fields belong to saved history rather than Discord progress messages.
use super::formatting::{
    compact_multiline, field_line, routine_log_sections_body, run_outcome_section,
    run_started_section,
};
use super::{ClaimedRoutineRun, RoutineRunOutcome};
use crate::services::cluster::node_registry::resolve_self_instance_id_without_config;
use crate::services::routines::store::RoutineRecord;
use serde_json::Value;

pub(super) fn started(claimed: &ClaimedRoutineRun, mode: Option<&str>) -> String {
    let mut fields = vec![field_line(
        "execution_node",
        compact_multiline(&resolve_self_instance_id_without_config(), 160),
    )];
    if let Some(mode) = mode {
        fields.push(field_line("execution_mode", compact_multiline(mode, 40)));
    }
    fields.push(field_line(
        "execution_strategy",
        &claimed.execution_strategy,
    ));
    append_placement(run_started_section(claimed), fields)
}

pub(super) fn outcome(routine: &RoutineRecord, outcome: &RoutineRunOutcome) -> String {
    let history = run_outcome_section(routine, outcome, None);
    let Some(result) = outcome
        .result_json
        .as_ref()
        .filter(|_| outcome.action == "agent")
    else {
        return history;
    };
    let value = |key| {
        result
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    };
    let field = match value("status") {
        Some("deferred") => value("deferred_reason")
            .map(|reason| field_line("deferred_reason", compact_multiline(reason, 120))),
        // The deferral and admission records can name a backend before any turn starts.
        Some("started" | "completed" | "provider_error") if value("turn_id").is_some() => {
            value("execution_mode")
                .map(|backend| field_line("execution_backend", compact_multiline(backend, 40)))
        }
        _ => None,
    };
    append_placement(history, field.into_iter().collect())
}

fn append_placement(mut history: String, fields: Vec<String>) -> String {
    if !fields.is_empty() {
        history.push_str("\n\n");
        history.push_str(&routine_log_sections_body(vec![("실행 위치", fields)]));
    }
    history
}

use crate::services::routines::DeleteRoutineResult;

fn audit_agent_label(agent_id: Option<&str>, empty_label: &'static str) -> String {
    agent_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(empty_label)
        .to_string()
}

pub(super) fn audit_routine_delete(routine_id: &str, result: &DeleteRoutineResult) {
    let (outcome, owner, caller) = match result {
        DeleteRoutineResult::Deleted {
            run_history_deleted,
            routine_agent_id,
            caller_agent_id,
        } => {
            tracing::info!(
                event = "routine_delete_audit",
                outcome = "deleted",
                routine_id = %routine_id,
                owner = %audit_agent_label(routine_agent_id.as_deref(), "unowned"),
                caller = %audit_agent_label(caller_agent_id.as_deref(), "unresolved"),
                deleted_runs = *run_history_deleted,
                "routine hard delete audited"
            );
            return;
        }
        DeleteRoutineResult::NotFound { caller_agent_id } => {
            ("not_found", Some("unknown"), caller_agent_id)
        }
        DeleteRoutineResult::NotDetached {
            routine_agent_id,
            caller_agent_id,
            ..
        } => ("not_detached", routine_agent_id.as_deref(), caller_agent_id),
        DeleteRoutineResult::InFlight {
            routine_agent_id,
            caller_agent_id,
        } => ("in_flight", routine_agent_id.as_deref(), caller_agent_id),
        DeleteRoutineResult::Forbidden {
            owner,
            caller_agent_id,
        } => ("forbidden", Some(owner.as_str()), caller_agent_id),
    };
    let unowned = if outcome == "forbidden" {
        "unknown"
    } else {
        "unowned"
    };
    tracing::warn!(
        event = "routine_delete_audit",
        outcome,
        routine_id = %routine_id,
        owner = %audit_agent_label(owner, unowned),
        caller = %audit_agent_label(caller.as_deref(), "unresolved"),
        "routine hard delete rejected"
    );
}

use crate::services::routines::DeleteRoutineResult;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoutineDeleteAuditLevel {
    Info,
    Warn,
}

#[derive(Debug, PartialEq, Eq)]
struct RoutineDeleteAuditRecord {
    outcome: &'static str,
    routine_id: String,
    owner: String,
    caller: String,
    deleted_runs: Option<u64>,
    level: RoutineDeleteAuditLevel,
}

fn audit_agent_label(agent_id: Option<&str>, empty_label: &'static str) -> String {
    agent_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(empty_label)
        .to_string()
}

fn routine_delete_audit_record(
    routine_id: &str,
    result: &DeleteRoutineResult,
) -> RoutineDeleteAuditRecord {
    match result {
        DeleteRoutineResult::Deleted {
            run_history_deleted,
            routine_agent_id,
            caller_agent_id,
        } => RoutineDeleteAuditRecord {
            outcome: "deleted",
            routine_id: routine_id.to_string(),
            owner: audit_agent_label(routine_agent_id.as_deref(), "unowned"),
            caller: audit_agent_label(caller_agent_id.as_deref(), "unresolved"),
            deleted_runs: Some(*run_history_deleted),
            level: RoutineDeleteAuditLevel::Info,
        },
        DeleteRoutineResult::NotFound { caller_agent_id } => RoutineDeleteAuditRecord {
            outcome: "not_found",
            routine_id: routine_id.to_string(),
            owner: "unknown".to_string(),
            caller: audit_agent_label(caller_agent_id.as_deref(), "unresolved"),
            deleted_runs: None,
            level: RoutineDeleteAuditLevel::Warn,
        },
        DeleteRoutineResult::NotDetached {
            routine_agent_id,
            caller_agent_id,
            ..
        } => RoutineDeleteAuditRecord {
            outcome: "not_detached",
            routine_id: routine_id.to_string(),
            owner: audit_agent_label(routine_agent_id.as_deref(), "unowned"),
            caller: audit_agent_label(caller_agent_id.as_deref(), "unresolved"),
            deleted_runs: None,
            level: RoutineDeleteAuditLevel::Warn,
        },
        DeleteRoutineResult::InFlight {
            routine_agent_id,
            caller_agent_id,
        } => RoutineDeleteAuditRecord {
            outcome: "in_flight",
            routine_id: routine_id.to_string(),
            owner: audit_agent_label(routine_agent_id.as_deref(), "unowned"),
            caller: audit_agent_label(caller_agent_id.as_deref(), "unresolved"),
            deleted_runs: None,
            level: RoutineDeleteAuditLevel::Warn,
        },
        DeleteRoutineResult::Forbidden {
            owner,
            caller_agent_id,
        } => RoutineDeleteAuditRecord {
            outcome: "forbidden",
            routine_id: routine_id.to_string(),
            owner: audit_agent_label(Some(owner), "unknown"),
            caller: audit_agent_label(caller_agent_id.as_deref(), "unresolved"),
            deleted_runs: None,
            level: RoutineDeleteAuditLevel::Warn,
        },
    }
}

pub(super) fn audit_routine_delete(routine_id: &str, result: &DeleteRoutineResult) {
    let record = routine_delete_audit_record(routine_id, result);
    match (record.level, record.deleted_runs) {
        (RoutineDeleteAuditLevel::Info, Some(deleted_runs)) => {
            tracing::info!(
                event = "routine_delete_audit",
                outcome = record.outcome,
                routine_id = %record.routine_id,
                owner = %record.owner,
                caller = %record.caller,
                deleted_runs = deleted_runs,
                "routine hard delete audited"
            );
        }
        _ => {
            tracing::warn!(
                event = "routine_delete_audit",
                outcome = record.outcome,
                routine_id = %record.routine_id,
                owner = %record.owner,
                caller = %record.caller,
                "routine hard delete rejected"
            );
        }
    }
}

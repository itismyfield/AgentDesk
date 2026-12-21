use serde::Serialize;
use serde_json::{Value, json};

use super::contract::Severity;
use super::startup::LATEST_STARTUP_DOCTOR_ENDPOINT;
use crate::domain::fix_safety::FixSafety;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClassifiedReason {
    pub(crate) raw: String,
    pub(crate) subsystem: &'static str,
    pub(crate) severity: Severity,
    pub(crate) fix_safety: FixSafety,
    pub(crate) summary: String,
    pub(crate) next_step: String,
}

impl ClassifiedReason {
    fn new(
        raw: &str,
        subsystem: &'static str,
        severity: Severity,
        fix_safety: FixSafety,
        summary: impl Into<String>,
        next_step: impl Into<String>,
    ) -> Self {
        Self {
            raw: raw.to_string(),
            subsystem,
            severity,
            fix_safety,
            summary: summary.into(),
            next_step: next_step.into(),
        }
    }

    fn evidence(&self) -> Value {
        json!({
            "raw": self.raw,
            "subsystem": self.subsystem,
            "severity": self.severity.as_str(),
            "fix_safety": self.fix_safety.as_str(),
            "summary": self.summary,
            "next_step": self.next_step,
        })
    }
}

fn startup_doctor_report_next_step() -> String {
    format!("inspect the startup doctor report via {LATEST_STARTUP_DOCTOR_ENDPOINT}")
}

fn format_bytes(bytes_str: &str) -> String {
    bytes_str
        .parse::<u64>()
        .ok()
        .map(|b| {
            const KB: u64 = 1024;
            const MB: u64 = KB * 1024;
            const GB: u64 = MB * 1024;
            if b >= GB {
                format!("{:.1} GB", b as f64 / GB as f64)
            } else if b >= MB {
                format!("{:.1} MB", b as f64 / MB as f64)
            } else if b >= KB {
                format!("{:.1} KB", b as f64 / KB as f64)
            } else {
                format!("{b} B")
            }
        })
        .unwrap_or_else(|| bytes_str.to_string())
}

pub(crate) fn classify_degraded_reason(raw: &str) -> ClassifiedReason {
    use FixSafety::{ExplicitRestartRequired, NotFixable, ReadOnly};
    use Severity::{Error, Warning};
    const PROVIDER: &str = "provider_runtime";
    const WORKER: &str = "worker_recovery";
    let reason = |subsystem: &'static str,
                  severity: Severity,
                  fix_safety: FixSafety,
                  summary: String,
                  next_step: String| {
        ClassifiedReason::new(raw, subsystem, severity, fix_safety, summary, next_step)
    };
    let parts: Vec<&str> = raw.split(':').collect();
    match parts.as_slice() {
        ["provider", provider, "pending_queue_depth", depth] => reason(
            PROVIDER,
            Warning,
            ReadOnly,
            format!("provider {provider} has pending queue depth {depth}"),
            format!("inspect provider {provider} active turn and queue state"),
        ),
        ["provider", provider, "disconnected"] => reason(
            PROVIDER,
            Error,
            ExplicitRestartRequired,
            format!("provider {provider} is disconnected"),
            format!("check {provider} Discord token, gateway status, and dcserver logs"),
        ),
        ["provider", provider, "restart_pending"] => reason(
            PROVIDER,
            Error,
            ExplicitRestartRequired,
            format!("provider {provider} restart is pending"),
            "wait for restart completion or run explicit operator restart".to_string(),
        ),
        ["provider", provider, "reconcile_in_progress"] => reason(
            PROVIDER,
            Warning,
            ReadOnly,
            format!("provider {provider} reconcile is still in progress"),
            "wait for reconcile completion before dispatching new work".to_string(),
        ),
        // #5449: the reconcile outlived its boot-relative threshold, so waiting is no longer
        // the next step; the doctor diagnoses this state and does not act on it.
        ["provider", provider, "reconcile_stalled"] => reason(
            PROVIDER,
            Error,
            ReadOnly,
            format!("provider {provider} reconcile has not completed within its threshold"),
            format!(
                "inspect {provider} recovery/reconcile progress in dcserver logs; deploys stay blocked until it completes"
            ),
        ),
        // Standby is an expected cluster state, so the severity matches the catch-all (#5449).
        ["provider", provider, "gateway_standby"] => reason(
            PROVIDER,
            Warning,
            ReadOnly,
            format!("provider {provider} runs as standby without a gateway session"),
            format!("confirm which node holds the {provider} gateway singleton lease"),
        ),
        ["provider", provider, "tui_output_requires_gateway"] => reason(
            PROVIDER,
            Warning,
            ReadOnly,
            format!("provider {provider} leaves its TUI writer channels to the gateway"),
            format!("confirm the {provider} gateway node is up to serve those channels"),
        ),
        ["provider", provider, "deferred_hooks_backlog", count] => reason(
            PROVIDER,
            Warning,
            ReadOnly,
            format!("provider {provider} has deferred hook backlog {count}"),
            format!("inspect deferred hook backlog for provider {provider}"),
        ),
        ["provider", provider, "recovering_channels", count] => reason(
            PROVIDER,
            Warning,
            ReadOnly,
            format!("provider {provider} is recovering {count} channel(s)"),
            "wait for recovery or inspect stale recovery markers".to_string(),
        ),
        [
            "global_active_counter_out_of_bounds",
            raw_val,
            prov_val,
            fin_val,
        ] => {
            let raw_clean = raw_val.strip_prefix("raw=").unwrap_or(raw_val);
            let prov_clean = prov_val
                .strip_prefix("provider_active_turns=")
                .unwrap_or(prov_val);
            let fin_clean = fin_val
                .strip_prefix("global_finalizing=")
                .unwrap_or(fin_val);
            reason(
                "health",
                Warning,
                ReadOnly,
                format!(
                    "global active counter out of bounds (raw: {raw_clean}, provider: {prov_clean}, finalizing: {fin_clean})"
                ),
                "inspect global active counter tracking in dcserver logs".to_string(),
            )
        }
        ["no_providers_registered"] => reason(
            "provider_registry",
            Warning,
            ReadOnly,
            "no providers are currently registered".to_string(),
            "register a provider via the dashboard or check agentdesk.yaml".to_string(),
        ),
        ["startup_doctor_failed", count] => reason(
            "startup_doctor",
            Error,
            ReadOnly,
            format!("startup doctor reported {count} failure(s)"),
            startup_doctor_report_next_step(),
        ),
        ["startup_doctor_warned", count] => reason(
            "startup_doctor",
            Warning,
            ReadOnly,
            format!("startup doctor reported {count} warning(s)"),
            startup_doctor_report_next_step(),
        ),
        ["disk_low_free_bytes", bytes] => reason(
            "disk",
            Warning,
            ReadOnly,
            format!("disk has low free bytes: {}", format_bytes(bytes)),
            "free up disk space or increase disk capacity".to_string(),
        ),
        ["db_unavailable"] => reason(
            "postgres",
            Error,
            NotFixable,
            "database is unavailable".to_string(),
            "check Postgres/SQLite availability and server logs".to_string(),
        ),
        // #4515 PR2: worker-local recovery circuit reasons.
        ["worker_local_restart_budget_exhausted", worker] => reason(
            WORKER,
            Error,
            ExplicitRestartRequired,
            format!(
                "worker-local worker {worker} exhausted its restart budget and is permanently stopped"
            ),
            format!(
                "inspect dcserver logs for {worker} crash cause; the process exits for launchd KeepAlive restart unless the cross-process crash-loop guard held it"
            ),
        ),
        ["worker_local_loop_owned_terminated", worker] => reason(
            WORKER,
            Warning,
            ExplicitRestartRequired,
            format!(
                "un-migrated LoopOwned worker {worker} terminated unexpectedly and is not auto-restarted"
            ),
            format!(
                "inspect dcserver logs for {worker}; a dcserver restart is required to recover it"
            ),
        ),
        ["worker_local_restart_flapping", worker, count] => reason(
            WORKER,
            Warning,
            ReadOnly,
            format!(
                "worker-local worker {worker} restarted {count} time(s) within the budget window"
            ),
            format!("inspect dcserver logs for repeated {worker} exits"),
        ),
        _ => reason(
            "health",
            Warning,
            ReadOnly,
            raw.to_string(),
            "inspect detailed health payload".to_string(),
        ),
    }
}

pub(crate) fn reasons_evidence(reasons: &[ClassifiedReason]) -> Value {
    json!({
        "degraded_reasons": reasons
            .iter()
            .map(ClassifiedReason::evidence)
            .collect::<Vec<_>>()
    })
}

pub(crate) fn is_loopback_base_url(base: &str) -> bool {
    crate::utils::loopback_url::is_loopback_url(base, None)
}

pub(crate) type Measurement<T> = Result<T, FieldIssue>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct FieldIssue {
    pub(crate) field: String,
    pub(crate) code: &'static str,
    expected: &'static str,
    actual: &'static str,
}

impl FieldIssue {
    pub(crate) fn new(
        field: impl Into<String>,
        value: Option<&Value>,
        expected: &'static str,
    ) -> Self {
        let actual = match value {
            None => "missing",
            Some(Value::Null) => "null",
            Some(Value::Bool(_)) => "boolean",
            Some(Value::Number(_)) => "number",
            Some(Value::String(_)) => "string",
            Some(Value::Array(_)) => "array",
            Some(Value::Object(_)) => "object",
        };
        Self {
            field: field.into(),
            code: match actual {
                "missing" => "missing",
                "null" => "null",
                _ => "wrong_type",
            },
            expected,
            actual,
        }
    }
    pub(crate) fn describe(&self) -> String {
        format!(
            "unmeasured: {}/{}: expected {}, got {}",
            self.field, self.code, self.expected, self.actual
        )
    }
}

pub(crate) fn read<'a, T>(
    body: &'a Value,
    key: &str,
    expected: &'static str,
    parse: impl FnOnce(&'a Value) -> Option<T>,
) -> Measurement<T> {
    body.get(key)
        .and_then(parse)
        .ok_or_else(|| FieldIssue::new(key, body.get(key), expected))
}

pub(crate) fn boolean(body: &Value, key: &str) -> Measurement<bool> {
    read(body, key, "boolean", Value::as_bool)
}

pub(crate) fn count(body: &Value, key: &str) -> Measurement<usize> {
    read(body, key, "nonnegative integer fitting usize", |value| {
        value.as_u64().and_then(|n| usize::try_from(n).ok())
    })
}

pub(crate) fn degraded_reasons(body: &Value) -> Measurement<Vec<ClassifiedReason>> {
    let values = read(
        body,
        "degraded_reasons",
        "array of strings",
        Value::as_array,
    )?;
    values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value.as_str().map(classify_degraded_reason).ok_or_else(|| {
                let mut issue =
                    FieldIssue::new(format!("degraded_reasons[{index}]"), Some(value), "string");
                issue.code = "invalid_element";
                issue
            })
        })
        .collect()
}

#[cfg(test)]
mod health_classification_tests {
    use serde_json::json;

    use super::super::contract::Severity;
    use super::{LATEST_STARTUP_DOCTOR_ENDPOINT, classify_degraded_reason, reasons_evidence};
    use crate::domain::fix_safety::FixSafety;

    #[test]
    fn startup_doctor_reasons_point_to_latest_report_endpoint() {
        let expected_next_step =
            format!("inspect the startup doctor report via {LATEST_STARTUP_DOCTOR_ENDPOINT}");

        let failed = classify_degraded_reason("startup_doctor_failed:2");
        assert_eq!(failed.subsystem, "startup_doctor");
        assert_eq!(failed.summary, "startup doctor reported 2 failure(s)");
        assert_eq!(failed.next_step.as_str(), expected_next_step.as_str());

        let warned = classify_degraded_reason("startup_doctor_warned:3");
        assert_eq!(warned.subsystem, "startup_doctor");
        assert_eq!(warned.summary, "startup doctor reported 3 warning(s)");
        assert_eq!(warned.next_step.as_str(), expected_next_step.as_str());
    }

    /// #5449: the promoted reconcile reason is classified rather than echoed by
    /// the catch-all, and it escalates past `reconcile_in_progress` — the
    /// orchestrator turns Error/Critical into a failing check, so the promotion
    /// cannot read as progress.
    #[test]
    fn stalled_reconcile_classifies_above_in_progress() {
        let in_progress = classify_degraded_reason("provider:codex:reconcile_in_progress");
        let stalled = classify_degraded_reason("provider:codex:reconcile_stalled");

        assert_eq!(in_progress.severity, Severity::Warning);
        assert_eq!(stalled.subsystem, "provider_runtime");
        assert_eq!(stalled.severity, Severity::Error);
        assert_eq!(stalled.fix_safety, FixSafety::ReadOnly);
        assert!(stalled.summary.contains("codex"));
        // Not the generic catch-all (which echoes the raw string as summary).
        assert_ne!(stalled.summary, stalled.raw);
    }

    /// #5449: standby stops landing in the catch-all, and keeps the severity the
    /// catch-all already gave it so no deploy/doctor polarity moves.
    #[test]
    fn standby_provider_reason_is_named_without_changing_severity() {
        let standby = classify_degraded_reason("provider:codex:gateway_standby");

        assert_eq!(standby.subsystem, "provider_runtime");
        assert_eq!(standby.severity, Severity::Warning);
        assert_eq!(standby.fix_safety, FixSafety::ReadOnly);
        assert!(standby.summary.contains("standby"));
        assert_ne!(standby.summary, standby.raw);
    }

    /// The writer-channel restriction is classified with standby, not left to the catch-all.
    #[test]
    fn tui_gateway_reason_is_classified_with_standby() {
        let reason = classify_degraded_reason("provider:codex:tui_output_requires_gateway");

        assert_eq!(reason.subsystem, "provider_runtime");
        assert_eq!(reason.severity, Severity::Warning);
        assert!(reason.summary.contains("codex"));
        assert_ne!(reason.summary, reason.raw);
    }

    #[test]
    fn disk_low_free_bytes_reason_formats_bytes() {
        let reason = classify_degraded_reason("disk_low_free_bytes:104857600");
        assert_eq!(reason.subsystem, "disk");
        assert_eq!(reason.summary, "disk has low free bytes: 100.0 MB");

        let reason_invalid = classify_degraded_reason("disk_low_free_bytes:invalid");
        assert_eq!(reason_invalid.summary, "disk has low free bytes: invalid");
    }

    #[test]
    fn worker_recovery_reason_codes_classify() {
        // #4515 PR2: budget exhaustion is a fatal, restart-required error.
        let exhausted =
            classify_degraded_reason("worker_local_restart_budget_exhausted:github_sync");
        assert_eq!(exhausted.subsystem, "worker_recovery");
        assert_eq!(exhausted.severity, Severity::Error);
        assert_eq!(exhausted.fix_safety, FixSafety::ExplicitRestartRequired);
        assert!(exhausted.summary.contains("github_sync"));
        assert_ne!(exhausted.summary, exhausted.raw);

        // An un-migrated LoopOwned worker death is a warning needing a restart.
        let terminated =
            classify_degraded_reason("worker_local_loop_owned_terminated:watcher_supervisor");
        assert_eq!(terminated.subsystem, "worker_recovery");
        assert_eq!(terminated.severity, Severity::Warning);
        assert_eq!(terminated.fix_safety, FixSafety::ExplicitRestartRequired);
        assert!(terminated.summary.contains("watcher_supervisor"));
        assert_ne!(terminated.summary, terminated.raw);

        // Flapping is read-only informational.
        let flapping =
            classify_degraded_reason("worker_local_restart_flapping:session_discovery:3");
        assert_eq!(flapping.subsystem, "worker_recovery");
        assert_eq!(flapping.severity, Severity::Warning);
        assert_eq!(flapping.fix_safety, FixSafety::ReadOnly);
        assert!(flapping.summary.contains("session_discovery"));
        assert!(flapping.summary.contains('3'));
        assert_ne!(flapping.summary, flapping.raw);
    }

    #[test]
    fn global_active_counter_reason_is_actionable() {
        let reason = classify_degraded_reason(
            "global_active_counter_out_of_bounds:raw=4:provider_active_turns=2:global_finalizing=1",
        );

        assert_eq!(reason.subsystem, "health");
        assert_eq!(
            reason.summary,
            "global active counter out of bounds (raw: 4, provider: 2, finalizing: 1)"
        );
        assert_eq!(
            reason.next_step,
            "inspect global active counter tracking in dcserver logs"
        );
    }

    #[test]
    fn reasons_evidence_preserves_actionable_reason_contract() {
        let reason = classify_degraded_reason("db_unavailable");

        assert_eq!(
            reasons_evidence(&[reason]),
            json!({
                "degraded_reasons": [{
                    "raw": "db_unavailable",
                    "subsystem": "postgres",
                    "severity": "error",
                    "fix_safety": "not_fixable",
                    "summary": "database is unavailable",
                    "next_step": "check Postgres/SQLite availability and server logs",
                }]
            })
        );
    }
}

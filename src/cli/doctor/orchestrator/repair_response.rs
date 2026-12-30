use super::*;
use health::{FieldIssue, Measurement, read};

fn measured_label<T>(
    response: &Value,
    key: &str,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Measurement<T> {
    let value = read(response, key, "known string", Value::as_str)?;
    parse(value).ok_or_else(|| {
        let mut issue = FieldIssue::new(key, response.get(key), "known string");
        issue.code = "unknown_value";
        issue
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RepairStatus {
    Applied,
    Partial,
    Skipped,
}

fn response_status(response: &Value) -> Measurement<RepairStatus> {
    measured_label(response, "status", |status| match status {
        "applied" => Some(RepairStatus::Applied),
        "partial_repair" => Some(RepairStatus::Partial),
        "skipped" => Some(RepairStatus::Skipped),
        _ => None,
    })
}

fn safety_gate(response: &Value) -> &'static str {
    match response.get("safety_gate").and_then(Value::as_str) {
        Some("mailbox_not_found") => "mailbox_not_found",
        Some("expected_evidence_mismatch") => "expected_evidence_mismatch",
        Some("queue_not_empty") => "queue_not_empty",
        Some("execution_unverified") => "execution_unverified",
        Some("no_live_work_evidence") => "no_live_work_evidence",
        Some("tmux_ready_for_input_no_unsent_output") => "tmux_ready_for_input_no_unsent_output",
        _ => "repair_gate_unavailable",
    }
}

pub(super) fn classify(
    finding: &mailbox::MailboxFinding,
    channel_id: u64,
    response: Value,
) -> FixAction {
    let measured = measured_label(&response, "fix_safety", FixSafety::from_wire)
        .and_then(|safety| response_status(&response).map(|status| (safety, status)));
    let (safety, status) = match measured {
        Ok(measured) => measured,
        Err(issue) => {
            let (gate, label) = if issue.field == "fix_safety" {
                ("safety_classification_unavailable", "안전 등급을")
            } else {
                ("repair_status_unavailable", "상태를")
            };
            let (status, skipped) = match response.get("status") {
                Some(Value::String(value)) => (value.clone(), value == "skipped"),
                Some(value) => (value.to_string(), false),
                None => ("unmeasured".into(), false),
            };
            let detail = format!(
                "서버 수리 응답의 {label} 해석할 수 없습니다({}). 서버 응답 상태={status}; 실제 변경 여부를 확인하세요. 자동 재시도하지 않습니다.",
                issue.describe()
            );
            let mut action =
                FixAction::from_result(finding.id, "Stale Mailbox Repair", Err(detail))
                    .with_safety_gate(gate);
            action.skipped = skipped;
            if action.skipped {
                action.status = "skipped";
            }
            action.skipped_reason = Some(gate.into());
            return action.with_evidence(
                json!({"finding":finding.evidence, "repair":response, "measurement_issue":issue}),
            );
        }
    };
    let gate = safety_gate(&response);
    let classification = format!("fix_safety={}; safety_gate={gate}", safety.as_str());
    let mut action = match status {
        RepairStatus::Applied => FixAction::from_result(
            finding.id,
            "Stale Mailbox Repair",
            Ok(format!(
                "cleared stale mailbox state for channel {channel_id}; {classification}"
            )),
        ),
        RepairStatus::Partial => FixAction {
            id: finding.id,
            name: "Stale Mailbox Repair",
            status: "partial_repair",
            ok: false,
            detail: format!(
                "partial stale mailbox repair for channel {channel_id}; operator follow-up required; response {classification}"
            ),
            skipped: false,
            requires_explicit_consent: true,
            fix_safety: FixSafety::ExplicitRestartRequired,
            safety_gate: "partial_repair_requires_operator",
            skipped_reason: None,
            evidence: None,
        },
        RepairStatus::Skipped => FixAction::skipped(
            finding.id,
            "Stale Mailbox Repair",
            format!("skipped stale mailbox repair for channel {channel_id}; {classification}"),
            safety,
            response
                .get("skipped_reason")
                .and_then(Value::as_str)
                .unwrap_or("repair safety gate skipped the request"),
        ),
    };
    if status != RepairStatus::Partial {
        action.fix_safety = safety;
        action.safety_gate = gate;
    }
    action.with_evidence(json!({"finding":finding.evidence, "repair":response}))
}

pub(super) fn verification_checks(actions: &[FixAction]) -> Vec<Check> {
    actions.iter().filter(|action| matches!(action.safety_gate,
        "safety_classification_unavailable" | "repair_status_unavailable"))
        .map(|action| {
            let template = CheckTemplate::new(
                action.safety_gate,
                CheckGroup::ProviderRuntime,
                "Stale Mailbox Repair Response",
            );
            let mut check = template.fail(
                &action.detail,
                "doctor/dcserver 버전과 응답 형식을 확인하고 실제 변경 여부를 확인한 뒤 다시 진단하세요.",
            );
            check.evidence = action.evidence.clone();
            check
        }).collect()
}

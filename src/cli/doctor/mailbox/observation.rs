use super::*;
use crate::cli::doctor::health::{boolean, count, read};
use crate::domain::ids::{ChannelId, MessageId};
use serde::Deserialize;

pub(super) fn unavailable(snapshot: &Value, issue: FieldIssue) -> MailboxFinding {
    MailboxFinding {
        id: "mailbox_measurement_unavailable",
        detail: issue.describe(),
        evidence: json!({"mailbox": snapshot, "measurement_issue": issue}),
        live_work_present: Err(issue),
        request: None,
    }
}

fn measured_snapshot(snapshot: &Value) -> Measurement<Option<MailboxFinding>> {
    if let Some(error) = snapshot
        .get("session_lookup_error")
        .filter(|v| !v.is_null())
    {
        let mut issue = FieldIssue::new("session_lookup_error", Some(error), "null");
        if error.get("cause").and_then(Value::as_str) == Some("not_started") {
            issue.code = "not_started";
        }
        return Err(issue);
    }
    let channel_id = read(snapshot, "channel_id", "positive u64", |value| {
        ChannelId::deserialize(value).ok().map(ChannelId::get)
    })?;
    let cancel = boolean(snapshot, "has_cancel_token")?;
    let queue = count(snapshot, "queue_depth")?;
    let watcher = boolean(snapshot, "watcher_attached")?;
    let execution = read(
        snapshot,
        "execution",
        "mailbox execution observation",
        |value| serde_json::from_value::<MailboxExecution>(value.clone()).ok(),
    )?;
    if execution == MailboxExecution::Alive {
        return Ok(None);
    }
    let (id, detail) = if cancel {
        (
            "mailbox_busy_without_active_turn",
            "a cancel token after execution ended",
        )
    } else if queue == 0
        && boolean(snapshot, "session_record_present")?
        && matches!(
            read(snapshot, "session_status", "string", Value::as_str)?,
            "turn_active" | "working"
        )
    {
        (
            "tmux_missing_with_session_record",
            "a working session after execution ended",
        )
    } else {
        return Ok(None);
    };
    let execution_issue = || {
        FieldIssue::new(
            "execution",
            snapshot.get("execution"),
            "confirmed end for this mailbox",
        )
    };
    let MailboxExecution::Ended {
        nonce,
        revision,
        token_generation,
    } = &execution
    else {
        let mut issue = execution_issue();
        issue.code = "unconfirmed";
        return Err(issue);
    };
    if nonce.trim().is_empty() || revision.trim().is_empty() || token_generation.is_some() != cancel
    {
        return Err(execution_issue());
    }
    let provider = read(snapshot, "provider", "provider name", |value| {
        value.as_str().filter(|name| !name.trim().is_empty())
    })?;
    let message = read(
        snapshot,
        "active_user_message_id",
        "positive message ID or null",
        |value| {
            Option::<MessageId>::deserialize(value)
                .ok()
                .map(|id| id.map(MessageId::get))
        },
    )?;
    let relay = &snapshot["relay_health"];
    let blocked = queue > 0
        || boolean(snapshot, "queue_holds_input")?
        || boolean(snapshot, "recovery_started")?
        || message.is_some() != cancel
        || matches!(
            snapshot["session_status"].as_str(),
            Some("awaiting_bg" | "awaiting_user")
        )
        || read(relay, "active_turn", "known turn kind", |v| {
            v.as_str()
                .filter(|s| matches!(*s, "none" | "foreground" | "explicit_background"))
        })? == "explicit_background"
        || boolean(relay, "delivery_active")?
        || relay["tmux_alive"] == true;
    let evidence = json!({
        "mailbox": snapshot, "frontier_provenance": frontier_provenance_evidence(snapshot),
        "turn_state_sources": {
            "agent_turn_status": snapshot["agent_turn_status"], "queue_depth": queue,
            "execution": execution, "watcher_attached": watcher,
            "session_status": snapshot["session_status"], "session_record_present": snapshot["session_record_present"]
        },
        "session": {"record_present": snapshot["session_record_present"], "status": snapshot["session_status"]}
    });
    Ok(Some(MailboxFinding {
        id,
        detail: format!("channel {channel_id} has {detail}"),
        evidence,
        request: (!blocked).then(|| RepairRequest {
            provider: provider.to_owned(),
            expected_execution: execution,
            expected_active_user_message_id: message,
            channel_id,
            expected_has_cancel_token: cancel,
        }),
        live_work_present: Ok(blocked),
    }))
}

pub(crate) fn classify_mailbox_snapshot(snapshot: &Value) -> Option<MailboxFinding> {
    match measured_snapshot(snapshot) {
        Ok(finding) => finding,
        Err(issue) => {
            let code = issue.code;
            let mut finding = unavailable(snapshot, issue);
            finding.id = match code {
                "not_started" => "mailbox_session_lookup_not_started",
                "unconfirmed" => "mailbox_observation_unavailable",
                _ => finding.id,
            };
            Some(finding)
        }
    }
}

fn observation_unavailable(issue: FieldIssue, evidence: Value) -> MailboxFinding {
    let mut finding = unavailable(&Value::Null, issue);
    finding.evidence = evidence;
    finding.id = "mailbox_observation_unavailable";
    finding
}

fn unread_rows(body: &Value) -> Option<FieldIssue> {
    let field = "mailbox_observation_failures";
    let unread = match body.get(field) {
        None => false,
        Some(Value::Array(failures)) => failures
            .iter()
            .any(|failure| failure.get("read").and_then(Value::as_str) == Some("snapshot")),
        Some(value) => return Some(FieldIssue::new(field, Some(value), "array")),
    };
    let incomplete = body
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|provider| provider.get("runtime_state_complete") == Some(&Value::Bool(false)));
    (unread || incomplete).then(|| {
        let mut issue = FieldIssue::new("mailboxes", body.get("mailboxes"), "every actor read");
        issue.code = "incomplete";
        issue
    })
}

pub(crate) fn classify_mailbox_findings(body: &Value) -> Vec<MailboxFinding> {
    let Some(value) = body.get("mailboxes") else {
        return Vec::new();
    };
    let Some(mailboxes) = value.as_array() else {
        let issue = FieldIssue::new("mailboxes", Some(value), "array");
        let evidence = json!({"measurement_issue": issue});
        return vec![observation_unavailable(issue, evidence)];
    };
    let mut findings: Vec<_> = mailboxes
        .iter()
        .filter_map(classify_mailbox_snapshot)
        .collect();
    if let Some(issue) = unread_rows(body) {
        let evidence = json!({"measurement_issue": issue,
            "mailbox_observation_failures": body.get("mailbox_observation_failures")});
        findings.push(observation_unavailable(issue, evidence));
        return findings;
    }
    let aggregate = (|| -> Measurement<(usize, usize)> {
        let global = count(body, "global_active")?;
        let mut actual = 0;
        for (index, mailbox) in mailboxes.iter().enumerate() {
            let cancel = boolean(mailbox, "has_cancel_token").map_err(|mut issue| {
                issue.field = format!("mailboxes[{index}].{}", issue.field);
                issue
            })?;
            actual += usize::from(
                cancel
                    || mailbox.get("agent_turn_status").and_then(Value::as_str) == Some("active"),
            );
        }
        Ok((global, actual))
    })();
    match aggregate {
        Err(issue) => {
            let mut finding = unavailable(&Value::Null, issue.clone());
            finding.evidence = json!({"measurement_issue": issue});
            findings.push(finding);
        }
        Ok((global, actual)) if global > actual => findings.push(MailboxFinding {
            id: "global_active_without_active_turn",
            detail: format!("global_active={global} exceeds actual active mailbox turns={actual}"),
            evidence: json!({"turn_state_sources": {"global_active": global, "actual_active_turns": actual}}),
            live_work_present: Ok(true), request: None,
        }),
        _ => {}
    }
    findings
}

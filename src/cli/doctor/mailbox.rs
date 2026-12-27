mod observation;
use super::health::{FieldIssue, Measurement};
pub(crate) use observation::classify_mailbox_findings;
#[cfg(test)]
use observation::classify_mailbox_snapshot;

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub(crate) struct RepairRequest {
    pub(crate) channel_id: u64,
    pub(crate) expected_has_cancel_token: bool,
}

use serde_json::{Value, json};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MailboxFinding {
    pub(crate) id: &'static str,
    pub(crate) detail: String,
    pub(crate) evidence: Value,
    pub(crate) live_work_present: Measurement<bool>,
    pub(crate) request: Option<RepairRequest>,
}

pub(crate) fn frontier_provenance_evidence(snapshot: &Value) -> Value {
    let provenance = snapshot.get("frontier_provenance");
    let field = |key: &str| {
        provenance
            .and_then(|value| value.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    json!({
        "coord_observation": field("coord_observation"),
        "counterpart_coord_observation": field("counterpart_coord_observation"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mailbox_with_provenance(frontier_provenance: Value) -> Value {
        json!({
            "channel_id": 5_071_000_000_000_042u64,
            "has_cancel_token": true,
            "queue_depth": 0,
            "agent_turn_status": "active",
            "watcher_attached": false,
            "tmux_present": false,
            "process_present": false,
            "frontier_provenance": frontier_provenance,
        })
    }

    fn e2_provenance() -> Value {
        json!({
            "coord_observation": {"kind": "absent"},
            "counterpart_coord_observation": {"kind":"advanced", "offset":4_096},
        })
    }

    #[test]
    fn queue_depth_alone_no_longer_suppresses_the_busy_mailbox_finding() {
        let mut snapshot = mailbox_with_provenance(e2_provenance());
        snapshot["queue_depth"] = json!(3);

        let finding = classify_mailbox_snapshot(&snapshot)
            .expect("a queued channel whose turn may be dead is a finding, not silence");

        assert_eq!(finding.id, "mailbox_busy_without_active_turn");
        assert_eq!(finding.live_work_present, Ok(false));
    }

    #[test]
    fn live_tmux_or_process_still_suppresses_the_busy_mailbox_finding() {
        for key in ["tmux_present", "process_present"] {
            let mut snapshot = mailbox_with_provenance(e2_provenance());
            snapshot["queue_depth"] = json!(3);
            snapshot[key] = json!(true);

            if let Some(finding) = classify_mailbox_snapshot(&snapshot) {
                assert!(
                    finding.live_work_present == Ok(true),
                    "{key} must still count as live work, got finding {}",
                    finding.id
                );
            }
        }
    }

    #[test]
    fn working_session_without_a_process_is_reported_even_without_agent_status() {
        fn verdict(mutate: impl FnOnce(&mut Value)) -> (&'static str, bool) {
            let mut snapshot = mailbox_with_provenance(e2_provenance());
            mutate(&mut snapshot);
            let finding =
                classify_mailbox_snapshot(&snapshot).expect("a named finding, not silence");
            (
                finding.id,
                finding.live_work_present.expect("measured live work"),
            )
        }

        assert_eq!(
            verdict(|snapshot| {
                snapshot
                    .as_object_mut()
                    .expect("object")
                    .remove("agent_turn_status");
                snapshot["has_cancel_token"] = json!(false);
                snapshot["session_record_present"] = json!(true);
                snapshot["session_status"] = json!("working");
            }),
            ("tmux_missing_with_session_record", false)
        );
    }
}

mod observation;
use super::health::measurement::{FieldIssue, Measurement};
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

/// #5071 relay-tail S1 (I-4): the frontier provenance the health entry
/// publishes, read out by name for the doctor's evidence.
///
/// Design §2.3 routes the two witnesses to `cli/doctor` and the r1 review
/// (legA P1-2) measured that no CLI code named them — the whole mailbox
/// snapshot was already being embedded verbatim, so the fields were present and
/// unread, which is the same thing as absent for anyone reading doctor output.
/// This names them.
///
/// DISPLAY ONLY. Nothing here classifies: no finding is produced from these
/// values, no finding is suppressed by them, and no `fix_safety` or severity
/// consults them. `Value::Null` per field when the entry predates it, so an
/// older dcserver reports "not reported" rather than a fabricated reading.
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
        "durable_observation": field("durable_observation"),
        "hypothesis": field("hypothesis"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mailbox entry as `MailboxHealthSnapshot` serializes it, trimmed to the
    /// keys these predicates read plus the provenance block S1 publishes.
    fn mailbox_with_provenance(frontier_provenance: Value) -> Value {
        json!({
            "channel_id": 5_071_000_000_000_042u64,
            "has_cancel_token": true,
            "queue_depth": 0,
            "agent_turn_status": "active",
            "watcher_attached": false,
            "inflight_state_present": false,
            "tmux_present": false,
            "process_present": false,
            "active_dispatch_present": false,
            "frontier_provenance": frontier_provenance,
        })
    }

    fn e2_provenance() -> Value {
        json!({
            "coord_observation": {"kind": "absent"},
            "durable_observation": {
                "kind": "generation_unresolved",
                "relayed_start": 4_096,
                "row_generation_ns": 7,
                "live_generation_ns": Value::Null,
            },
            "counterpart_coord_observation": Value::Null,
            "hypothesis": "coord_entry_absent_with_durable_row",
        })
    }

    /// #5071 relay-tail S1 (I-4), design §2.3's "어디서" clause: the two
    /// witnesses and the hypothesis reach `cli/doctor`. Before this the CLI
    /// named none of them (r1 review, legA P1-2).
    #[test]
    fn doctor_evidence_carries_both_frontier_witnesses_and_the_hypothesis() {
        let finding = classify_mailbox_snapshot(&mailbox_with_provenance(e2_provenance()))
            .expect("a cancel token without live work is an existing finding");
        let provenance = &finding.evidence["frontier_provenance"];

        assert_eq!(provenance["coord_observation"]["kind"], "absent");
        assert_eq!(
            provenance["durable_observation"]["kind"],
            "generation_unresolved"
        );
        assert_eq!(provenance["durable_observation"]["relayed_start"], 4_096);
        assert_eq!(
            provenance["hypothesis"],
            "coord_entry_absent_with_durable_row"
        );
    }

    /// #5996 S3a: the reported shape — the mailbox still anchors a turn and the
    /// queue is not empty, with nothing else live. `queue_depth` alone used to
    /// read as live work, so `classify_mailbox_snapshot` returned `None` and
    /// `agentdesk doctor` said nothing at all about the wedged channel.
    #[test]
    fn queue_depth_alone_no_longer_suppresses_the_busy_mailbox_finding() {
        let mut snapshot = mailbox_with_provenance(e2_provenance());
        snapshot["queue_depth"] = json!(3);

        let finding = classify_mailbox_snapshot(&snapshot)
            .expect("a queued channel whose turn may be dead is a finding, not silence");

        assert_eq!(finding.id, "mailbox_busy_without_active_turn");
        // False is what carries the candidate to the route. The route decides.
        assert_eq!(finding.live_work_present, Ok(false));
    }
}

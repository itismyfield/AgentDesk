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

    /// A mailbox entry as `MailboxHealthSnapshot` serializes it, trimmed to the
    /// keys these predicates read plus the provenance block S1 publishes.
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
    fn doctor_evidence_carries_the_channel_and_counterpart_coordinates() {
        let finding = classify_mailbox_snapshot(&mailbox_with_provenance(e2_provenance()))
            .expect("a cancel token without live work is an existing finding");
        let provenance = &finding.evidence["frontier_provenance"];

        assert_eq!(provenance["coord_observation"]["kind"], "absent");
        assert_eq!(provenance["counterpart_coord_observation"]["offset"], 4_096);
    }

    /// An entry that predates the field reports the witnesses as unreported —
    /// never as a reading the poll did not make.
    #[test]
    fn doctor_evidence_reports_missing_provenance_as_null() {
        let mut snapshot = mailbox_with_provenance(e2_provenance());
        snapshot
            .as_object_mut()
            .expect("object")
            .remove("frontier_provenance");
        let finding = classify_mailbox_snapshot(&snapshot)
            .expect("the finding does not depend on provenance");

        assert!(finding.evidence["frontier_provenance"]["coord_observation"].is_null());
        assert!(finding.evidence["frontier_provenance"]["counterpart_coord_observation"].is_null());
    }

    /// The wiring is display only: which finding fires, whether it fires at
    /// all, and its `live_work_present` gate are identical with and without the
    /// provenance block, and identical across two provenances that name
    /// opposite hypotheses.
    #[test]
    fn frontier_provenance_changes_no_doctor_verdict() {
        let healthy_provenance = json!({
            "coord_observation": {"kind": "advanced", "offset": 8_192},
            "counterpart_coord_observation": Value::Null,
        });
        let mut without = mailbox_with_provenance(e2_provenance());
        without
            .as_object_mut()
            .expect("object")
            .remove("frontier_provenance");

        let verdicts = [
            classify_mailbox_snapshot(&mailbox_with_provenance(e2_provenance())),
            classify_mailbox_snapshot(&mailbox_with_provenance(healthy_provenance)),
            classify_mailbox_snapshot(&without),
        ]
        .map(|finding| finding.map(|f| (f.id, f.live_work_present)));

        assert_eq!(
            verdicts[0],
            Some(("mailbox_busy_without_active_turn", Ok(false)))
        );
        assert_eq!(verdicts[0], verdicts[1]);
        assert_eq!(verdicts[0], verdicts[2]);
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

    /// The subtraction is bounded to `queue_depth`. Each structural term still
    /// suppresses on its own, so the CLI does not widen into the shapes the
    /// route's own gates still own.
    #[test]
    fn live_tmux_process_or_dispatch_still_suppresses_the_busy_mailbox_finding() {
        for key in [
            "tmux_present",
            "process_present",
            "session_active_dispatch_id",
        ] {
            let mut snapshot = mailbox_with_provenance(e2_provenance());
            snapshot["queue_depth"] = json!(3);
            snapshot[key] = if key == "session_active_dispatch_id" {
                json!("dispatch")
            } else {
                json!(true)
            };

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

    // The aggregate classifier preserves per-mailbox findings and their reasons.
    #[test]
    fn classify_mailbox_findings_carries_the_per_mailbox_verdict() {
        let mut wedged = mailbox_with_provenance(e2_provenance());
        wedged["queue_depth"] = json!(3);
        let body = json!({ "mailboxes": [wedged], "global_active": 0 });

        let ids = classify_mailbox_findings(&body)
            .iter()
            .map(|finding| finding.id)
            .collect::<Vec<_>>();

        assert_eq!(ids, vec!["mailbox_busy_without_active_turn"]);
    }

    /// The one prohibition on this slice. The CLI identifies candidates; the
    /// route decides. `unread_bytes` is the tail term the route's liveness gate
    /// is being rebuilt around, so no verdict here may move with it — a CLI that
    /// judged progress for itself would be a second decider, which is the
    /// category error #5996 reports rather than a repair of it.
    #[test]
    fn no_unread_progress_field_changes_a_doctor_verdict() {
        let verdict_with = |unread: Value| {
            let mut snapshot = mailbox_with_provenance(e2_provenance());
            snapshot["queue_depth"] = json!(3);
            snapshot["unread_bytes"] = unread;
            classify_mailbox_snapshot(&snapshot)
                .map(|finding| (finding.id, finding.live_work_present))
        };

        let drained = verdict_with(json!(0));
        assert_eq!(
            drained,
            Some(("mailbox_busy_without_active_turn", Ok(false)))
        );
        assert_eq!(drained, verdict_with(json!(8_192)));
        assert_eq!(drained, verdict_with(Value::Null));
    }
}

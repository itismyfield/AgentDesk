use super::*;
use crate::domain::campaign::{
    decision_item::{ApprovalBinding, ApprovalTarget},
    definition::DefinitionInput,
    workflow_options::ApprovalGate,
};
use crate::services::campaign_execution::control::test_support::{
    binding, input, now, prepared, step, stop, with_action,
};
use serde_json::json;

fn rejection(state: &CampaignState, command: PublicCommand) -> Option<RejectionCode> {
    view(state, now())
        .commands
        .into_iter()
        .find(|c| c.command == command)
        .unwrap()
        .rejection
}

#[test]
fn server_view_serialization_has_explicit_versions_modes_nulls_and_public_command_names() {
    let state = prepared();
    let encoded = serde_json::to_value(view(&state, now())).unwrap();
    let object = encoded.as_object().unwrap();
    let mut keys: Vec<_> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let mut expected = vec![
        "execution_mode",
        "campaign_id",
        "as_of",
        "definition_revision",
        "run_id",
        "control_version",
        "last_event_sequence",
        "last_event_at",
        "control",
        "stop_mode",
        "stop_confirmed",
        "display",
        "execution_readiness",
        "unknown",
        "failed_count",
        "blocked_count",
        "reasons",
        "commands",
        "nodes",
        "sessions",
        "unreconciled_actions",
    ];
    expected.sort_unstable();
    assert_eq!(keys, expected);
    assert_eq!(encoded["execution_mode"], "server");
    assert_eq!(encoded["as_of"], "2026-10-28T06:00:00Z");
    assert_eq!(encoded["definition_revision"], 1);
    assert_eq!(encoded["run_id"], json!(null));
    assert_eq!(encoded["control_version"], json!(null));
    assert_eq!(encoded["stop_mode"], json!(null));
    assert_eq!(encoded["control"], "prepared");
    assert_eq!(encoded["display"], "prepared");
    assert_eq!(encoded["execution_readiness"], "unavailable");
    assert_eq!(
        encoded["commands"],
        json!([
            {"command": "edit_definition", "rejection": null},
            {"command": "start", "rejection": "execution_unavailable"},
            {"command": "stop_immediate", "rejection": "invalid_state"},
            {"command": "stop_finish_stage", "rejection": "invalid_state"},
            {"command": "resume", "rejection": "execution_unavailable"},
            {"command": "prepare_retry", "rejection": "execution_unavailable"}
        ])
    );
    assert_eq!(
        encoded["nodes"][0],
        json!({
            "id": "a", "runtime": {
                "stage": "requirements", "disposition": "pending", "series": 1,
                "quality_failures": 0, "repair_cycles": 0, "review_rounds": 0,
                "current_attempt": null, "main_integrated": false, "acceptance_complete": false,
                "evidence_current": false, "wait_reason": null,
                "required_inputs": [], "satisfied_inputs": [], "awaiting_human": false,
                "pending_gate": null, "wait_started_at": null, "evidence_url": null,
                "reminder_interval_seconds": null, "human_status": null
            }, "direct_successors": ["b"], "ready_after_main": ["b"]
        })
    );
}

#[test]
fn stop_requested_confirmed_and_stopped_serialize_separately_with_unknown_lock() {
    let requested = stop(
        &with_action(ActionState::Started, true),
        StopMode::Immediate,
    );
    let projected = view(&requested, now());
    assert_eq!(projected.display, DisplayState::Stopping);
    assert_eq!(projected.stop_mode, Some(StopMode::Immediate));
    assert!(!projected.stop_confirmed);
    let target = requested.run.as_ref().unwrap().actions["action"]
        .target
        .clone();
    let acknowledged = step(
        &requested,
        Command::AcknowledgeFence {
            expected_run: requested.run.as_ref().unwrap().id.clone(),
            target,
            control_version: 2,
        },
    );
    let confirmed = step(&acknowledged, Command::ConfirmStopFence);
    let projected = view(&confirmed, now());
    assert!(projected.stop_confirmed);
    assert_eq!(projected.control, CampaignControl::Stopping);
    assert_eq!(
        rejection(&confirmed, PublicCommand::EditDefinition),
        Some(RejectionCode::InvalidState)
    );
    let reconciled = step(
        &confirmed,
        Command::ObserveAction {
            action_id: "action".into(),
            binding: Box::new(binding(&confirmed)),
            observation: ActionObservation::Reconciled {
                evidence: "actual effect".into(),
            },
        },
    );
    let stopped = step(&reconciled, Command::ConfirmStopped);
    assert_eq!(view(&stopped, now()).display, DisplayState::Stopped);
    assert_eq!(rejection(&stopped, PublicCommand::EditDefinition), None);
    let mut missing = stopped.clone();
    missing.run.as_mut().unwrap().sessions.clear();
    assert!(view(&missing, now()).unknown);
    assert_eq!(
        rejection(&missing, PublicCommand::EditDefinition),
        Some(RejectionCode::SessionsNotGone)
    );
    let unknown = step(
        &stopped,
        Command::ObserveSession {
            identity: binding(&stopped).session,
            observation: SessionObservation::Unknown {
                reason: "host unreachable".into(),
                last_observed_at: None,
            },
        },
    );
    let projected = view(&unknown, now());
    assert!(projected.unknown);
    assert_eq!(
        rejection(&unknown, PublicCommand::EditDefinition),
        Some(RejectionCode::SessionsNotGone)
    );
    assert!(
        projected
            .reasons
            .iter()
            .any(|r| r.code == ReasonCode::ObservationUnknown)
    );
    assert_eq!(
        serde_json::to_value(projected).unwrap()["sessions"][0]["observation"]["state"],
        "unknown"
    );
}

#[test]
fn dashboard_v3_awaiting_deploy_uses_only_current_unstarted_deploy_actions() {
    let mut state = with_action(ActionState::Planned, true);
    let runtime = |state: &CampaignState| {
        serde_json::to_value(view(state, now())).unwrap()["nodes"][0]["runtime"].clone()
    };
    assert_eq!(runtime(&state)["human_status"], json!(null));
    for (phase, status) in [
        (ActionState::Planned, json!("awaiting_deploy")),
        (ActionState::Claimed, json!("awaiting_deploy")),
        (ActionState::StartPending, json!(null)),
        (ActionState::Started, json!(null)),
    ] {
        let action = state
            .run
            .as_mut()
            .unwrap()
            .actions
            .get_mut("action")
            .unwrap();
        action.kind = ActionKind::Deploy;
        action.state = phase;
        assert_eq!(runtime(&state)["human_status"], status, "{phase:?}");
    }
    let action = state
        .run
        .as_mut()
        .unwrap()
        .actions
        .get_mut("action")
        .unwrap();
    action.state = ActionState::Planned;
    action.binding.control_version -= 1;
    assert_eq!(runtime(&state)["human_status"], json!(null));
    state.control = CampaignControl::Stopped;
    assert_eq!(runtime(&state)["human_status"], json!(null));
}

fn join_definition() -> DefinitionInput {
    let mut definition = input();
    definition.nodes[1].dependencies.push("c".into());
    definition
}

#[test]
fn join_gate_inputs_follow_main_integration() {
    let mut definition = join_definition();
    definition.workflow_options.as_mut().unwrap().start = true;
    let prepared = control::create_definition("campaign".into(), definition, "create-key", now())
        .unwrap()
        .state;
    let mut state = step(
        &prepared,
        Command::BeginRun {
            expected_revision: 1,
            run_id: "run".into(),
        },
    );
    state.nodes.get_mut("a").unwrap().main_integrated = true;
    let completed = state.nodes.get_mut("c").unwrap();
    completed.disposition = NodeDisposition::Complete;
    completed.acceptance_complete = true;

    let join_runtime = |state: &CampaignState| {
        serde_json::to_value(view(state, now())).unwrap()["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["id"] == "b")
            .unwrap()["runtime"]
            .clone()
    };
    let partial = join_runtime(&state);
    assert_eq!(partial["required_inputs"], json!(["a", "c"]));
    assert_eq!(partial["satisfied_inputs"], json!(["a"]));
    assert_eq!(partial["awaiting_human"], false);
    assert_eq!(partial["pending_gate"], serde_json::Value::Null);

    state.nodes.get_mut("c").unwrap().main_integrated = true;
    let opening = join_runtime(&state);
    assert_eq!(
        opening["pending_gate"]["required_inputs"],
        json!(["a", "c"])
    );
    assert_eq!(
        opening["pending_gate"]["satisfied_inputs"],
        json!(["a", "c"])
    );
    assert_eq!(opening["pending_gate"]["awaiting_human"], true);
    let state = step(
        &state,
        Command::OpenApprovalGate {
            binding: Box::new(ApprovalBinding {
                run_id: "run".into(),
                node_id: "b".into(),
                gate: ApprovalGate::Start,
                definition_revision: state.definition_revision,
                target: ApprovalTarget::Candidate {
                    base_sha: "base".into(),
                    head_sha: "candidate".into(),
                },
                policy_hash: "policy".into(),
            }),
        },
    );
    let waiting = join_runtime(&state);
    assert_eq!(waiting["required_inputs"], json!(["a", "c"]));
    assert_eq!(waiting["satisfied_inputs"], json!(["a", "c"]));
    assert_eq!(waiting["human_status"], "awaiting_approval");
    assert_eq!(waiting["awaiting_human"], true);
    for key in ["required_inputs", "satisfied_inputs", "awaiting_human"] {
        assert_eq!(waiting["pending_gate"][key], waiting[key]);
    }
}

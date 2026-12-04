use serde_json::{Value, json};

use crate::domain::campaign::definition;
use crate::domain::campaign::model::{CampaignState, Command, Decision};
use crate::services::campaign_execution::control::{self, test_support as domain};

fn options(required: bool) -> Value {
    json!({
        "start": required, "implementation": required, "review": required,
        "landing": required, "merge": required, "deploy": required
    })
}

fn configured(mut state: CampaignState) -> CampaignState {
    let mut input = serde_json::to_value(state.definition.input()).unwrap();
    input["workflow_options"] = options(true);
    state.definition =
        definition::validate_definition(serde_json::from_value(input).unwrap()).unwrap();
    state
}

fn target(gate: &str, head: char) -> Value {
    let sha = head.to_string().repeat(40);
    match gate {
        "merge" => json!({"kind": "pull_request", "number": 7438, "head_sha": sha}),
        "deploy" => json!({"kind": "main", "sha": sha}),
        _ => json!({"kind": "candidate", "base_sha": "a".repeat(40), "head_sha": sha}),
    }
}

fn binding(state: &CampaignState, gate: &str) -> Value {
    json!({
        "run_id": state.run.as_ref().unwrap().id,
        "node_id": "a", "gate": gate,
        "definition_revision": state.definition_revision,
        "target": target(gate, 'b'), "policy_hash": "c".repeat(64)
    })
}

fn evidence() -> Value {
    json!({
        "decision_ref": "i7438-m1-approval",
        "response_ref": "https://github.com/itismyfield/AgentDesk/discussions/7438#discussioncomment-1",
        "response_at": domain::now()
    })
}

fn open(binding: &Value) -> Command {
    serde_json::from_value(json!({"command": "open_approval_gate", "binding": binding})).unwrap()
}

fn approve(binding: &Value, evidence: &Value) -> Command {
    serde_json::from_value(json!({
        "command": "approve_gate", "binding": binding, "evidence": evidence
    }))
    .unwrap()
}

fn apply(state: &CampaignState, command: Command, key: &str) -> Decision {
    let mut envelope = domain::envelope(command);
    envelope.idempotency_key = key.into();
    control::decide(state, &envelope).unwrap()
}

#[test]
fn approve_requires_every_binding_coordinate_to_match_the_current_gate() {
    let state = configured(domain::running());
    let requested = binding(&state, "review");
    let opened = apply(&state, open(&requested), "open").state;
    let mut changed = Vec::new();
    for (field, value) in [
        ("run_id", json!("other-run")),
        ("node_id", json!("b")),
        ("gate", json!("implementation")),
        ("definition_revision", json!(state.definition_revision + 1)),
        ("policy_hash", json!("d".repeat(64))),
    ] {
        let mut other = requested.clone();
        other[field] = value;
        changed.push((field, other));
    }
    for (field, value) in [
        (
            "kind",
            json!({"kind": "pull_request", "number": 7438, "head_sha": "b".repeat(40)}),
        ),
        (
            "base_sha",
            json!({"kind": "candidate", "base_sha": "d".repeat(40), "head_sha": "b".repeat(40)}),
        ),
        ("head_sha", target("review", 'd')),
    ] {
        let mut other = requested.clone();
        other["target"] = value;
        changed.push((field, other));
    }
    assert_eq!(changed.len(), 8);
    for (field, other) in changed {
        assert!(
            control::decide(&opened, &domain::envelope(approve(&other, &evidence()))).is_err(),
            "accepted a changed {field}"
        );
    }
    assert_eq!(
        apply(&opened, approve(&requested, &evidence()), "approve")
            .events
            .len(),
        1
    );
}

#[test]
fn fresh_approval_rechecks_the_current_run_and_revision_even_after_approval() {
    let state = configured(domain::running());
    let requested = binding(&state, "review");
    let opened = apply(&state, open(&requested), "open").state;
    let approved = apply(&opened, approve(&requested, &evidence()), "approve").state;
    let mut edited = approved.clone();
    edited.definition_revision += 1;
    assert!(control::decide(&edited, &domain::envelope(approve(&requested, &evidence()))).is_err());
    let mut replaced = approved;
    replaced.run.as_mut().unwrap().id = "another-run".into();
    assert!(
        control::decide(
            &replaced,
            &domain::envelope(approve(&requested, &evidence()))
        )
        .is_err()
    );
}

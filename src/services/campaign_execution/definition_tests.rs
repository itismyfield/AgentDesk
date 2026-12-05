use crate::domain::campaign::definition::*;
use serde_json::{Value, json};

fn input() -> DefinitionInput {
    serde_json::from_value(json!({
        "repository": "adk", "title": "Persistence", "goal": "Keep accepted work across restart",
        "profile_version": "v1",
        "nodes": [
            {"id": "a", "title": "Implement", "issue_url": "https://github.com/itismyfield/AgentDesk/issues/7438",
             "acceptance": [{"id": "restart", "description": "Accepted state survives restart", "verification": "test"},
                            {"id": "deploy", "description": "Observe deployed revision", "verification": "deployment"}],
             "dependencies": [], "group": null},
            {"id": "b", "title": "Verify", "issue_url": "https://github.com/itismyfield/AgentDesk/issues/7438",
             "acceptance": [{"id": "restart", "description": "Verify main revision", "verification": "main"}],
             "dependencies": ["a"], "group": "verification"}
        ]
    })).unwrap()
}

#[test]
fn definition_rejects_unknown_and_execution_fields_at_every_input_level() {
    let original = serde_json::to_value(input()).unwrap();
    for field in [
        "status",
        "stage",
        "round",
        "assignee",
        "session",
        "session_id",
        "provider",
        "evidence",
        "head",
        "auto_queue",
        "acceptance_complete",
        "unexpected",
    ] {
        for node in [false, true] {
            let mut body = original.clone();
            let target = if node {
                &mut body["nodes"][0]
            } else {
                &mut body
            };
            target[field] = Value::Bool(true);
            let error = serde_json::from_value::<DefinitionInput>(body)
                .unwrap_err()
                .to_string();
            assert!(error.contains("unknown field"), "{field}: {error}");
        }
        let mut body = original.clone();
        body["nodes"][0]["acceptance"][0][field] = Value::Bool(true);
        assert!(
            serde_json::from_value::<DefinitionInput>(body)
                .unwrap_err()
                .to_string()
                .contains("unknown field")
        );
    }
}

#[test]
fn definition_cycle_path_excludes_downstream_residue_and_closes_actual_back_edge() {
    let mut value = input();
    value.nodes[0].dependencies = vec!["b".into()];
    let mut downstream = value.nodes[0].clone();
    downstream.id = "downstream".into();
    downstream.dependencies = vec!["a".into()];
    value.nodes.insert(0, downstream);
    let error = validate_definition(value.clone()).unwrap_err();
    assert_eq!(error.code, DefinitionErrorCode::Cycle);
    assert_eq!(error.path, ["a", "b", "a"]);
    for pair in error.path.windows(2) {
        assert!(
            value
                .nodes
                .iter()
                .find(|n| n.id == pair[0])
                .unwrap()
                .dependencies
                .contains(&pair[1])
        );
    }
    value = input();
    value.nodes[0].dependencies = vec!["a".into()];
    assert_eq!(validate_definition(value).unwrap_err().path, ["a", "a"]);
}

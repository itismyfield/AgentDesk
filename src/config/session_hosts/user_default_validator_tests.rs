use super::*;

fn fixture(instance_id: Option<&str>, execution_node: &str) -> crate::config::Config {
    let socket = std::env::temp_dir().join("fixture").join("herdr.sock");
    serde_json::from_value(serde_json::json!({
        "server": {}, "cluster": {"instance_id": instance_id},
        "agents": [{"id": "fixture", "name": "fixture", "channels": {
            "claude": {"id": "41", "runtime": "tui"}, "qwen": "fixture-qwen"
        }}],
        "session_hosts": {"herdr": {
            "endpoints": {"one": {"mode": "user_default", "execution_node": execution_node,
                "socket_path": socket, "herdr_session": "agentdesk"}},
            "channels": {"41": "one"}
        }}
    }))
    .unwrap()
}

#[test]
fn user_default_without_an_adapter_is_refused_unless_its_node_is_known_to_be_remote() {
    for (instance_id, refused) in [
        (Some("test-node"), true),
        (Some(" test-node "), true),
        (None, true),
        (Some("  "), true),
        (Some("other-node"), false),
    ] {
        let config = fixture(instance_id, "test-node");
        assert_eq!(
            user_default_platform(&config, false).is_err(),
            refused,
            "instance_id {instance_id:?}"
        );
        assert!(user_default_platform(&config, true).is_ok());
    }
}

#[test]
fn retired_or_missing_mode_is_rejected_at_decode() {
    let config = fixture(Some("test-node"), "test-node");
    let mut value = serde_json::to_value(config).unwrap();
    let roundtrip: crate::config::Config = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        roundtrip.agents[0]
            .channels
            .get("qwen")
            .and_then(|channel| channel.channel_name())
            .as_deref(),
        Some("fixture-qwen")
    );
    let endpoint = &mut value["session_hosts"]["herdr"]["endpoints"]["one"];
    endpoint["mode"] = serde_json::json!("legacy_dedicated");
    assert!(
        serde_json::from_value::<crate::config::session_hosts::EndpointConfig>(endpoint.clone())
            .is_err()
    );
    endpoint.as_object_mut().unwrap().remove("mode");
    assert!(
        serde_json::from_value::<crate::config::session_hosts::EndpointConfig>(endpoint.clone())
            .is_err()
    );
}

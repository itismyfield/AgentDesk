use super::*;
use serde_json::{Value, json};

fn fixture() -> InflightTurnState {
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        775_601,
        None,
        7,
        8,
        9,
        "한글 입력".into(),
        Some("pin-sid".into()),
        Some("pin-session".into()),
        Some("/tmp/pin-output.jsonl".into()),
        None,
        42,
    );
    row.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    row.turn_nonce = Some("pin-episode".into());
    row.full_response = "남겨 둔 응답".into();
    row
}

fn valid_pin(row: &InflightTurnState) -> Value {
    json!({
        "input": {
            "uuid": "native-user",
            "source_file": [1, 2],
            "range": [42, 142],
            "receipt_start": 42,
            "row_digest": "row-digest",
            "frame_digest": "frame-digest",
            "session_id": row.session_id,
            "output_path": row.output_path,
            "tmux_session": row.tmux_session_name,
            "spawn_nonce": "pane-incarnation",
            "direct": false
        },
        "provider": row.provider,
        "channel_id": row.channel_id,
        "request_owner_user_id": row.request_owner_user_id,
        "user_msg_id": row.user_msg_id,
        "turn_nonce": row.turn_nonce,
        "started_at": row.started_at
    })
}

fn write_raw(row: &InflightTurnState, encoded: &Value) {
    let path = inflight_state_path(
        &inflight_runtime_root().unwrap(),
        &ProviderKind::Claude,
        row.channel_id,
    );
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec(encoded).unwrap()).unwrap();
}

#[test]
fn f6_corrupt_native_pin_keeps_remaining_inflight_row() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let row = fixture();
    let expected = serde_json::to_value(&row).unwrap();
    let mut missing_input_field = valid_pin(&row);
    missing_input_field["input"]
        .as_object_mut()
        .unwrap()
        .remove("uuid");
    let mut wrong_nested_type = valid_pin(&row);
    wrong_nested_type["input"]["range"] = json!([42, "broken"]);
    for pin in [
        json!("broken"),
        json!({}),
        missing_input_field,
        wrong_nested_type,
    ] {
        let mut encoded = expected.clone();
        encoded["native_stop_user_pin"] = pin.clone();
        write_raw(&row, &encoded);
        let loaded = load_inflight_state(&ProviderKind::Claude, row.channel_id)
            .unwrap_or_else(|| panic!("malformed pin must not discard its row: {pin}"));
        assert!(loaded.native_stop_user_pin.is_none());
        assert_eq!(serde_json::to_value(loaded).unwrap(), expected);
    }
}

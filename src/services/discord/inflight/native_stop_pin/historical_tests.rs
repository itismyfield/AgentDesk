use super::*;
use std::os::unix::fs::MetadataExt;

fn fixture() -> (tempfile::TempDir, InflightTurnState) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("historical.jsonl");
    let prefix = b"unrelated malformed bytes before the pinned range\n";
    let raw = serde_json::json!({
        "type": "user", "uuid": "native-A", "sessionId": "historical-session",
        "message": {"role": "user", "content": "historical input"}
    })
    .to_string()
        + "\n";
    std::fs::write(&path, [prefix.as_slice(), raw.as_bytes()].concat()).unwrap();
    let metadata = path.metadata().unwrap();
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        780_701,
        None,
        7,
        8,
        9,
        "historical input".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.turn_nonce = Some("episode-A".into());
    let input = NativeUserPin {
        uuid: "native-A".into(),
        source_file: (metadata.dev(), metadata.ino()),
        range: (prefix.len() as u64, metadata.len()),
        receipt_start: 0,
        row_digest: blake3::hash(raw.as_bytes()).to_hex().to_string(),
        frame_digest: "unused-historical-frame".into(),
        session_id: "historical-session".into(),
        output_path: path.display().to_string(),
        tmux_session: "historical-pane".into(),
        spawn_nonce: Some("historical-incarnation".into()),
        direct: false,
    };
    row.native_stop_user_pin = Some(VerifiedNativeUserPin::new(&row, input).unwrap());
    (directory, row)
}

#[test]
fn historical_input_rejects_replaced_paths_and_symlinks() {
    let (directory, row) = fixture();
    let input = &row.native_stop_user_pin.as_ref().unwrap().input;
    let replacement = directory.path().join("replacement.jsonl");
    std::fs::copy(&input.output_path, &replacement).unwrap();
    std::fs::rename(&replacement, &input.output_path).unwrap();
    assert!(!historical_input_verified(&row));
    let link = directory.path().join("transcript-link");
    std::os::unix::fs::symlink(&input.output_path, &link).unwrap();
    let mut linked = row.clone();
    let input = &mut linked.native_stop_user_pin.as_mut().unwrap().input;
    input.output_path = link.display().to_string();
    input.source_file.1 = std::fs::metadata(&input.output_path).unwrap().ino();
    assert!(!historical_input_verified(&linked));
}

#[test]
fn drain_restart_native_pin_authorizes_only_its_tmux_execution() {
    use crate::domain::human_input::native_source::Execution;
    use crate::domain::lifecycle::InflightRestartMode;
    use crate::services::agent_protocol::RuntimeHandoffKind;

    let (_directory, mut row) = fixture();
    row.restart_mode = Some(InflightRestartMode::DrainRestart);
    row.runtime_kind = Some(RuntimeHandoffKind::ClaudeTui);
    row.tmux_session_name = Some("historical-pane".into());
    row.session_id = Some("historical-session".into());
    assert!(historical_input_verified(&row));
    let expected = Some(Execution::Tmux {
        owner: "historical-pane",
        nonce: "historical-incarnation",
    });
    let projected = row.clone().native_projection();
    assert_eq!(projected.native_execution(), expected);
    assert_eq!(
        projected.output_path,
        Some(
            row.native_stop_user_pin
                .as_ref()
                .unwrap()
                .input
                .output_path
                .clone()
        )
    );

    let mut successor = row.clone();
    successor.turn_nonce = Some("episode-B".into());
    assert_ne!(successor.native_projection().native_execution(), expected);
    row.tmux_execution_nonce = Some("other-incarnation".into());
    assert_ne!(row.native_projection().native_execution(), expected);
}

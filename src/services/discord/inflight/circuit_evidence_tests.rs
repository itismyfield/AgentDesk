//! Cases marked `cfg(unix)` need a journaled or escrowed handoff, which Windows refuses
//! because it has no durable directory sync.

use super::clear_store::request_inflight_abandon_if_matches_in_root;
use super::*;
use serde_json::{Value, json};

pub(crate) fn seed(root: &Path, channel: u64) -> (InflightTurnState, Value) {
    let mut row = InflightTurnState::new(
        ProviderKind::Claude,
        channel,
        None,
        7,
        11,
        12,
        "answer".into(),
        Some("session".into()),
        Some("fixture-session".into()),
        Some("/tmp/alpha-output.jsonl".into()),
        None,
        0,
    );
    row.turn_nonce = Some("original-turn".into());
    row.full_response = "answer".into();
    row.response_sent_offset = row.full_response.len();
    let evidence = json!({
        "version": 1,
        "evidence_id": "alpha-evidence-a",
        "origin": {
            "episode_key": "original-episode",
            "provider": "claude", "channel_id": channel,
            "offset_authority_channel_id": channel,
            "open_obligation_id": 41,
            "source": {"session_id": "session", "tmux_session_name": "fixture-session",
                       "output_path": "/tmp/alpha-output.jsonl", "spawn_identity": null},
            "delivery_authority": "watcher_lease",
            "binding": "Unresolved"
        },
        "range_start": 0, "confirmed_end_exclusive": 128,
        "producer": "watcher_direct"
    });
    let mut value = serde_json::to_value(&row).unwrap();
    value["pending_circuit_evidence"] = json!([evidence.clone()]);
    let path = inflight_state_path(root, &ProviderKind::Claude, channel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    (row, evidence)
}

#[cfg(unix)]
pub(crate) fn handed_off(root: &Path, channel: u64, evidence: &Value) -> bool {
    [
        "discord_circuit_evidence",
        "discord_circuit_evidence_escrow",
    ]
    .into_iter()
    .any(|store| {
        let dir = root
            .parent()
            .unwrap()
            .join(store)
            .join("claude")
            .join(channel.to_string());
        fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                entry.path().extension().is_some_and(|ext| ext == "json")
                    && fs::read(entry.path())
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                        .as_ref()
                        == Some(evidence)
            })
        })
    })
}

fn abandon(root: &Path, row: &InflightTurnState) -> GuardedClearOutcome {
    request_inflight_abandon_if_matches_in_root(
        root,
        &ProviderKind::Claude,
        row.channel_id,
        row.user_msg_id,
        "fixture-token",
    )
}

#[cfg(unix)]
#[test]
fn alpha_storage_failure_preserves_row() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("runtime/discord_inflight");
    let (row, evidence) = seed(&root, 57155);
    let path = inflight_state_path(&root, &ProviderKind::Claude, row.channel_id);
    let before = fs::read(&path).unwrap();
    for store in [
        "discord_circuit_evidence",
        "discord_circuit_evidence_escrow",
    ] {
        fs::write(root.parent().unwrap().join(store), "blocked").unwrap();
    }
    assert_eq!(abandon(&root, &row), GuardedClearOutcome::IoError);
    assert_eq!(fs::read(&path).unwrap(), before);
    for store in [
        "discord_circuit_evidence",
        "discord_circuit_evidence_escrow",
    ] {
        fs::remove_file(root.parent().unwrap().join(store)).unwrap();
    }
    assert_eq!(abandon(&root, &row), GuardedClearOutcome::Cleared);
    assert!(handed_off(&root, row.channel_id, &evidence));
}

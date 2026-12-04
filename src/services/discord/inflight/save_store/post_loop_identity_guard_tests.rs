use super::save_store::save_inflight_state_if_identity_unchanged_in_root;
use super::*;

#[test]
fn post_loop_finalize_saves_require_matching_identity() {
    let temp = tempfile::TempDir::new().expect("inflight root");
    let root = temp.path();
    let provider = ProviderKind::Codex;
    let mut original = InflightTurnState::new(
        provider.clone(),
        44_259,
        None,
        7,
        77_010,
        18,
        "user prompt".to_string(),
        Some("session".to_string()),
        Some("AgentDesk-codex-post-loop".to_string()),
        Some("/tmp/AgentDesk-codex-post-loop.jsonl".to_string()),
        None,
        512,
    );
    original.full_response = "partial response".to_string();
    original.long_running_placeholder_active = true;
    let path = inflight_state_path(root, &provider, original.channel_id);
    save_inflight_state_in_root(root, &original).expect("seed current turn row");
    let original = read_inflight_state_content(&path).expect("persisted current turn row");

    let mut finalize = original.clone();
    finalize.long_running_placeholder_active = false;
    let caller = "turn_bridge::post_loop_finalize::pending_long_running_open";
    assert_eq!(
        save_inflight_state_if_identity_unchanged_in_root(root, &finalize, caller),
        GuardedSaveOutcome::Saved,
    );
    let persisted = read_inflight_state_content(&path).expect("same-turn finalize row");
    assert!(!persisted.long_running_placeholder_active);

    let mut newer_turn = original;
    newer_turn.user_msg_id += 1;
    save_inflight_state_in_root(root, &newer_turn).expect("replace row with newer turn");
    assert_eq!(
        save_inflight_state_if_identity_unchanged_in_root(root, &finalize, caller),
        GuardedSaveOutcome::SuccessorOwned,
    );
    let persisted = read_inflight_state_content(&path).expect("newer turn row");
    assert_eq!(persisted.user_msg_id, newer_turn.user_msg_id);
    assert!(persisted.long_running_placeholder_active);
}

//! #5464 (#5071 T5) S2 / #4267: `guarded_persist`'s tests, in a sibling file.
//!
//! The fence's production half is ~380 LoC of authority predicates and the
//! tests that pin it — the sixteen-cell mirror table, the production-driven
//! fixtures, the rollover and candidate-cleanup cases — are three times that.
//! Inline, that ratio is what `audit_maintainability`'s `parent_test_residue`
//! check counts as a decomposition graveyard: opening the file costs the tokens
//! of a 1.5k-line module to read 380 lines of production logic. Moving the
//! module here keeps the test paths (`guarded_persist::tests::*`) and the
//! `super::*` import surface byte-identical while the production file reads as
//! what it is.

use super::*;
use crate::services::discord::inflight::{
    GuardedSaveOutcome, load_inflight_state, save_inflight_state,
};

fn owner_state(channel_id: u64, user_msg_id: u64) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Codex,
        channel_id,
        Some("adk-stream-tick".to_string()),
        343_742_347_365_974_026,
        user_msg_id,
        0,
        "user prompt".to_string(),
        Some("session".to_string()),
        Some("AgentDesk-codex-stream-tick".to_string()),
        Some("/tmp/AgentDesk-codex-stream-tick.jsonl".to_string()),
        Some("/tmp/AgentDesk-codex-stream-tick.input".to_string()),
        512,
    );
    state.last_offset = 512;
    state
}

fn with_runtime_root<T>(test: impl FnOnce() -> T) -> T {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    test()
}

#[test]
fn reowned_flush_skips_without_clobbering_or_retrying_dirty() {
    with_runtime_root(|| {
        let channel = ChannelId::new(4_259_102);
        let mut stale = owner_state(channel.get(), 77_010);
        let expected = crate::services::discord::inflight::InflightTurnIdentity::from_state(&stale);
        let mut persisted_baseline = stale.clone();
        stale.full_response = "stale answer".to_string();

        let mut successor = owner_state(channel.get(), 99_999);
        successor.full_response = "new owner answer".to_string();
        successor.last_offset = 8_192;
        save_inflight_state(&successor).expect("seed successor row");
        let mut expected_current_message = (stale.current_msg_id, stale.current_msg_len);
        let mut detached_current_msg_id =
            detached_current_msg_id_from_durable(stale.current_msg_id);

        let outcome = persist_stream_tick_state(
            &mut persisted_baseline,
            &mut stale,
            &expected,
            &mut expected_current_message,
            &mut detached_current_msg_id,
            channel,
            "turn_bridge::stream_tick::dirty_flush_test",
        );

        assert!(outcome.is_identity_mismatch_legacy());
        assert!(!dirty_after_guarded_save(outcome));
        let persisted =
            load_inflight_state(&ProviderKind::Codex, channel.get()).expect("persisted row");
        assert_eq!(persisted.user_msg_id, 99_999);
        assert_eq!(persisted.full_response, "new owner answer");
        assert_eq!(persisted.last_offset, 8_192);
    });
}

#[tokio::test(flavor = "current_thread")]
async fn strict_fence_loses_authority_before_visible_mutation() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let channel = ChannelId::new(4_259_110);
    let mut stale = owner_state(channel.get(), 77_010);
    stale.current_msg_id = 1;
    stale.current_msg_len = 9;
    save_inflight_state(&stale).expect("seed bridge owner row");
    let expected = crate::services::discord::inflight::InflightTurnIdentity::from_state(&stale);
    let mut persisted_baseline = stale.clone();

    stale.full_response = "stale bridge response".to_string();
    stale.current_msg_id = 2;
    stale.current_msg_len = 10;
    let mut expected_current_message = (1, 9);
    let mut current_msg_id = MessageId::new(2);
    let mut pending_candidate = Some(current_msg_id);
    let mut bridge_created_candidate = Some(current_msg_id);

    let mut watcher = persisted_baseline.clone();
    watcher.full_response = "watcher-owned response".to_string();
    watcher.set_relay_owner_kind(crate::services::discord::inflight::RelayOwnerKind::Watcher);
    save_inflight_state(&watcher).expect("watcher takes relay authority");

    let gateway = super::super::provider_output_guard_tests::CapturingGateway::default();
    let intended_authority =
        crate::services::discord::inflight::StreamRelayAuthority::from_state(&stale);
    let actor_nonce = persisted_baseline.turn_nonce.clone();
    let outcome = fence_stream_tick_visible_mutation_with_candidate_cleanup(
        StreamTickCandidateSaveContext {
            gateway: &gateway,
            provider: &ProviderKind::Codex,
            token_hash: "strict-fence-test",
            channel_id: channel,
            persisted_baseline: &mut persisted_baseline,
            inflight_state: &mut stale,
            expected_identity: &expected,
            expected_current_message: &mut expected_current_message,
            current_msg_id: &mut current_msg_id,
            pending_current_message_candidate: &mut pending_candidate,
            bridge_created_response_placeholder_msg_id: &mut bridge_created_candidate,
            captured_nonce: actor_nonce.as_deref(),
        },
        "turn_bridge::stream_tick::strict_authority_interleaving_test",
    )
    .await;
    let authority =
        visible_mutation_authority_after_guarded_save(outcome, &stale, intended_authority);
    if authority == VisibleMutationAuthority::Authorized {
        TurnGateway::edit_message(
            &gateway,
            channel,
            current_msg_id,
            "forbidden stale mutation",
        )
        .await
        .expect("test mutation");
    }

    assert!(outcome.is_identity_mismatch_legacy());
    assert_eq!(authority, VisibleMutationAuthority::AuthorityLost);
    assert!(gateway.edits.lock().expect("edits lock").is_empty());
    assert_eq!(
        gateway.deletes.lock().expect("deletes lock").as_slice(),
        &[2]
    );
    assert_eq!(pending_candidate, None);
    assert_eq!(bridge_created_candidate, None);
    assert_eq!(expected_current_message, (1, 9));
    assert_eq!(current_msg_id, MessageId::new(1));
    assert_eq!(stale.full_response, "watcher-owned response");
    let durable =
        load_inflight_state(&ProviderKind::Codex, channel.get()).expect("watcher row survives");
    assert_eq!(
        durable.effective_relay_owner_kind(),
        crate::services::discord::inflight::RelayOwnerKind::Watcher
    );
    assert_eq!(
        serde_json::to_value(&stale).unwrap(),
        serde_json::to_value(&durable).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&persisted_baseline).unwrap(),
        serde_json::to_value(&durable).unwrap()
    );
}

/// A local the successor's row already overwrote carries the successor's nonce on both sides, so
/// only the bridge actor's own start nonce can refuse the exit flush that would bind it.
#[tokio::test(flavor = "current_thread")]
async fn exit_flush_nonce_collision_7219() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let gateway = super::super::provider_output_guard_tests::CapturingGateway::default();
    let channel = ChannelId::new(7_219_201);
    let successor = owner_state(channel.get(), 77_010);
    save_inflight_state(&successor).expect("seed the successor episode");
    let path = crate::services::discord::inflight::inflight_state_path(
        &crate::services::discord::inflight::inflight_runtime_root().unwrap(),
        &ProviderKind::Codex,
        channel.get(),
    );
    let successor_bytes = std::fs::read(&path).unwrap();
    let expected = crate::services::discord::inflight::InflightTurnIdentity::from_state(&successor);
    let mut baseline = successor.clone();
    let mut local = successor.clone();
    local.current_msg_id = 2;
    local.current_msg_len = 10;
    let (mut expected_message, mut current) = ((0, 0), MessageId::new(2));
    let (mut pending, mut created) = (Some(current), Some(current));
    assert_ne!(successor.turn_nonce.as_deref(), Some("bridge-actor-a"));
    assert!(
        !settle_pending_current_message_candidate_on_loop_exit(StreamTickCandidateSaveContext {
            gateway: &gateway,
            provider: &ProviderKind::Codex,
            token_hash: "exit-flush-nonce-7219",
            channel_id: channel,
            persisted_baseline: &mut baseline,
            inflight_state: &mut local,
            expected_identity: &expected,
            expected_current_message: &mut expected_message,
            current_msg_id: &mut current,
            pending_current_message_candidate: &mut pending,
            bridge_created_response_placeholder_msg_id: &mut created,
            captured_nonce: Some("bridge-actor-a"),
        })
        .await
    );
    assert_eq!(std::fs::read(&path).unwrap(), successor_bytes);
    assert_eq!(pending, None);
    assert_eq!(
        gateway.deletes.lock().expect("deletes lock").as_slice(),
        &[2]
    );
}

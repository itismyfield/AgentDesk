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
use crate::services::discord::inflight::{GuardedSaveOutcome, save_inflight_state};

fn owner_state(channel_id: u64, user_msg_id: u64) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Codex,
        channel_id,
        Some("adk-stream-tick".to_string()),
        42_531,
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
/// The one cell S4 moves, at the seam that decides it — and the cells that must
/// NOT move with it. The mismatch family is an exact-episode veto rather than a
/// structural signal (design r3 ERRATUM R3-E4-3), so it keeps its termination
/// right; `IoError` stays retryable.
#[test]
fn a_vanished_row_suppresses_without_ending_stream_lifecycle() {
    let bridge = owner_state(4_259_124, 77_010);
    let intended = crate::services::discord::inflight::StreamRelayAuthority::from_state(&bridge);
    assert!(intended.bridge_owns_relay());

    let suppressed = visible_mutation_authority_after_guarded_save(
        GuardedSaveOutcome::RowAbsent,
        &bridge,
        intended,
    );
    assert_eq!(suppressed, VisibleMutationAuthority::Suppressed);
    assert_eq!(
        suppressed.mutation_permission(),
        Some(false),
        "`None` here is `return_authority_lost!()`, which skips post_loop_finalize \
         and orphans the finished answer inside the deleted row",
    );

    for (unmoved, expected) in [
        (
            GuardedSaveOutcome::AuthorityPinned,
            VisibleMutationAuthority::AuthorityLost,
        ),
        (
            GuardedSaveOutcome::Unnameable,
            VisibleMutationAuthority::AuthorityLost,
        ),
        (
            GuardedSaveOutcome::SuccessorOwned,
            VisibleMutationAuthority::AuthorityLost,
        ),
        (GuardedSaveOutcome::IoError, VisibleMutationAuthority::Retry),
    ] {
        assert_eq!(
            visible_mutation_authority_after_guarded_save(unmoved, &bridge, intended),
            expected,
            "{unmoved:?} is not a structural signal and must not move with the vanished row",
        );
    }
}

/// Production reproduction of the warm-follow-up wedge: this turn's own
/// watcher advances the durable `current_msg_id` through the real
/// `persist_watcher_stream_progress_locked` writer while the relay-authority
/// triple stays bridge-owned (`none`). Before the fix the strict fence
/// returned `IdentityMismatch`, which this mapping collapsed into
/// `AuthorityLost`; `mutation_permission() == None` is exactly the condition
/// `stream_tick.rs`'s `authorize_visible_mutation!` turns into
/// `return_authority_lost!()` → `StreamLoopOutcome::AuthorityLost` →
/// `turn_bridge/mod.rs`'s `inflight_guard.defuse(); return;`, i.e. the branch
/// that SKIPS `post_loop_finalize` and orphans the row with the finished
/// answer inside it. Asserting a non-`None` permission here is the assertion
/// that `post_loop_finalize` is still reachable.
#[test]
fn same_authority_watcher_epoch_advance_keeps_bridge_lifecycle_authority() {
    with_runtime_root(|| {
        let channel = ChannelId::new(4_259_120);
        let bridge_placeholder_msg_id = 1_534_511_598_012_600_371_u64;
        let watcher_rollover_msg_id = 1_534_511_625_615_311_000_u64;

        let mut state = owner_state(channel.get(), 77_010);
        state.current_msg_id = bridge_placeholder_msg_id;
        state.current_msg_len = 21;
        state.full_response = "헤드번팅".to_string();
        save_inflight_state(&state).expect("seed bridge-owned row");
        let expected = crate::services::discord::inflight::InflightTurnIdentity::from_state(&state);
        let mut persisted_baseline = state.clone();
        let mut expected_current_message = (state.current_msg_id, state.current_msg_len);
        let mut detached_current_msg_id =
            detached_current_msg_id_from_durable(state.current_msg_id);

        // This turn's own watcher rolls the visible message forward. It
        // deliberately does NOT touch any relay-owner field, so the
        // authority triple stays byte-identical.
        let answer = "헤드번팅 그거 고양이가 하는 거 아님?".to_string();
        assert!(answer.starts_with(&state.full_response));
        assert_eq!(
            crate::services::discord::inflight::persist_watcher_stream_progress_locked(
                &ProviderKind::Codex,
                channel.get(),
                Some(&expected),
                "AgentDesk-codex-stream-tick",
                crate::services::discord::inflight::WatcherStreamProgressPatch {
                    current_msg_id: Some(watcher_rollover_msg_id),
                    full_response: answer.clone(),
                    response_sent_offset: 0,
                    current_tool_line: None,
                    prev_tool_status: None,
                    task_notification_kind: None,
                    any_tool_used: false,
                    has_post_tool_text: true,
                    streaming_rollover_frozen_msg_ids: Vec::new(),
                },
            ),
            crate::services::discord::inflight::WatcherProgressOutcome::Saved,
        );

        // The bridge carries an unsaved local chunk into the preflight fence.
        // It is a forward-compatible prefix of the durable body, as two
        // readers of one stream produce, so the merge can accept it.
        state.full_response = "헤드번팅 그거".to_string();
        let intended_authority =
            crate::services::discord::inflight::StreamRelayAuthority::from_state(&state);
        assert!(
            intended_authority.bridge_owns_relay(),
            "relay_owner_kind=none is BRIDGE authority, not an absent owner",
        );

        let outcome = persist_stream_tick_visible_mutation_fence(
            &mut persisted_baseline,
            &mut state,
            &expected,
            &mut expected_current_message,
            &mut detached_current_msg_id,
            channel,
            "turn_bridge::stream_tick::authority_preflight",
        );

        assert_eq!(
            outcome,
            GuardedSaveOutcome::Saved,
            "a same-authority epoch advance by our own watcher is not a hostile takeover",
        );
        assert_eq!(
            (state.current_msg_id, state.current_msg_len),
            (watcher_rollover_msg_id, 21),
            "the fence must adopt the durable epoch",
        );
        assert_eq!(
            expected_current_message,
            (watcher_rollover_msg_id, 21),
            "the tick baseline must resync so the next tick does not re-trip",
        );
        assert_eq!(
            state.full_response, answer,
            "the adopted row must carry the answer forward into the delivery path",
        );

        let authority =
            visible_mutation_authority_after_guarded_save(outcome, &state, intended_authority);
        assert_eq!(authority, VisibleMutationAuthority::Authorized);
        assert_eq!(
            authority.mutation_permission(),
            Some(true),
            "None here is `return_authority_lost!()`, which skips post_loop_finalize",
        );
    });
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

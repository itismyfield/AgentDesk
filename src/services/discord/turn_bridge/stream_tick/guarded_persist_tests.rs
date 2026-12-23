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
        let bridge_placeholder_msg_id = 1_552_091_866_667_000_000_u64;
        let watcher_rollover_msg_id = 1_555_110_400_000_000_000_u64;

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
            false,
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

/// The orphan-delete half of the #5149 wedge, asserted at the seam that
/// owns it (`persist_stream_tick_state_with_candidate_cleanup_mode`'s
/// `Saved`-but-a-different-epoch branch) rather than at the fence test.
///
/// #5149 made a same-authority durable epoch advance return `Saved` instead
/// of ending the turn, which made this shape reachable: the bridge has
/// already CREATED its own rollover message on Discord and is holding it as
/// `pending_current_message_candidate`, and then the merge keeps this turn's
/// own watcher's durable epoch instead of the bridge's. The bridge's message
/// is now bound to nothing. `expected_current_message` and `current_msg_id`
/// are both resynced to the durable epoch, so no other caller ever sees the
/// abandoned id again — if it is not deleted right here it is a stray.
///
/// Not a virgin seam: the "competing" leg of
/// `candidate_cleanup_covers_saved_competing_reowned_and_missing_rows`
/// already reaches the same delete line, via `settle_pending_current_message_
/// candidate_on_loop_exit` (loop exit, `MergeConcurrentOwner` mode) with a
/// durable epoch that beat the local one. What this test adds on top of that
/// leg is the `StrictBridgeMutation` mode, the specific #5149 shape (this
/// turn's own watcher advancing the epoch with the relay-authority triple
/// untouched), an explicit assert on the gateway's delete list rather than a
/// pooled one, and the durable-row-not-rewound assert.
#[tokio::test(flavor = "current_thread")]
async fn abandoned_local_rollover_is_deleted_when_the_fence_adopts_a_durable_epoch() {
    let temp = tempfile::TempDir::new().expect("runtime root");
    let _env_reset = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
    let channel = ChannelId::new(4_259_122);
    let bridge_bound_msg_id = 1_552_091_866_667_000_000_u64;
    let watcher_rollover_msg_id = 1_555_110_400_000_000_000_u64;
    let abandoned_bridge_rollover_msg_id = 1_558_128_933_334_000_000_u64;

    let mut state = owner_state(channel.get(), 77_010);
    state.current_msg_id = bridge_bound_msg_id;
    state.current_msg_len = 4;
    state.full_response = "base".to_string();
    save_inflight_state(&state).expect("seed bridge-owned row");
    let expected = crate::services::discord::inflight::InflightTurnIdentity::from_state(&state);
    let mut persisted_baseline = state.clone();
    let mut expected_current_message = (bridge_bound_msg_id, 4_usize);

    // This turn's own watcher rolls the durable epoch forward and leaves
    // every relay-owner field alone, so the strict fence stays on its merge
    // path instead of ending bridge authority.
    let mut watcher = persisted_baseline.clone();
    watcher.full_response = "base plus shared plus watcher tail".to_string();
    watcher.response_sent_offset = watcher.full_response.len();
    watcher.current_msg_id = watcher_rollover_msg_id;
    watcher.current_msg_len = 21;
    save_inflight_state(&watcher).expect("watcher advances the durable epoch");
    assert_eq!(
        crate::services::discord::inflight::StreamRelayAuthority::from_state(&watcher),
        crate::services::discord::inflight::StreamRelayAuthority::from_state(&persisted_baseline),
        "the watcher must not have touched relay authority",
    );

    // Meanwhile the bridge created its OWN rollover message on Discord and
    // still holds it unbound. Its body is a prefix of the watcher's, as two
    // readers of one stream produce, so the merge accepts and the epoch —
    // not the body — is what gets abandoned.
    state.full_response = "base plus shared".to_string();
    state.current_msg_id = abandoned_bridge_rollover_msg_id;
    state.current_msg_len = 16;
    let mut current_msg_id = MessageId::new(abandoned_bridge_rollover_msg_id);
    let mut pending_candidate = Some(current_msg_id);
    let mut bridge_created_candidate = Some(current_msg_id);

    let gateway = super::super::provider_output_guard_tests::CapturingGateway::default();
    let actor_nonce = persisted_baseline.turn_nonce.clone();
    let outcome = fence_stream_tick_visible_mutation_with_candidate_cleanup(
        StreamTickCandidateSaveContext {
            gateway: &gateway,
            provider: &ProviderKind::Codex,
            token_hash: "abandoned-local-rollover-test",
            channel_id: channel,
            persisted_baseline: &mut persisted_baseline,
            inflight_state: &mut state,
            expected_identity: &expected,
            expected_current_message: &mut expected_current_message,
            current_msg_id: &mut current_msg_id,
            pending_current_message_candidate: &mut pending_candidate,
            bridge_created_response_placeholder_msg_id: &mut bridge_created_candidate,
            captured_nonce: actor_nonce.as_deref(),
        },
        "turn_bridge::stream_tick::abandoned_local_rollover_test",
    )
    .await;

    assert_eq!(
        outcome,
        GuardedSaveOutcome::Saved,
        "a same-authority epoch advance must not end the turn",
    );
    assert_eq!(
        (state.current_msg_id, state.current_msg_len),
        (watcher_rollover_msg_id, 21),
        "the durable epoch wins, so the bridge's own rollover is the abandoned one",
    );
    assert_eq!(
        gateway.deletes.lock().expect("deletes lock").as_slice(),
        &[abandoned_bridge_rollover_msg_id],
        "the abandoned local rollover must be deleted, not left as a Discord orphan",
    );
    assert_eq!(
        pending_candidate, None,
        "a deleted candidate must not be retried",
    );
    assert_eq!(
        bridge_created_candidate, None,
        "the bridge-created placeholder id must be released with the delete",
    );
    assert_eq!(expected_current_message, (watcher_rollover_msg_id, 21));
    assert_eq!(current_msg_id, MessageId::new(watcher_rollover_msg_id));
    assert_eq!(
        load_inflight_state(&ProviderKind::Codex, channel.get())
            .expect("durable row survives")
            .current_msg_id,
        watcher_rollover_msg_id,
        "the delete must not have rewound the durable epoch",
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

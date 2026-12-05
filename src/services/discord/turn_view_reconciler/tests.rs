use super::serenity::{ChannelId, MessageId};
use super::*;
fn target() -> TurnViewTarget {
    target_with(100_000_000_000_001, 100_000_000_000_101)
}
fn target_with(channel_id: u64, message_id: u64) -> TurnViewTarget {
    TurnViewTarget::intake_user_message(ChannelId::new(channel_id), MessageId::new(message_id))
}
fn owner(generation: u64, suffix: &str) -> TurnViewOwner {
    TurnViewOwner::new(generation, format!("turn-{suffix}"))
}

fn expected(emoji: char, identity: &str) -> (char, String) {
    (emoji, identity.to_string())
}

fn clear_persisted(target: TurnViewTarget) {
    TurnViewReconciler::default().delete_persisted_target(target, "test_clear");
}

fn persisted_path(target: TurnViewTarget) -> std::path::PathBuf {
    TurnViewReconciler::persisted_target_path(target).expect("turn view persisted path")
}

fn persisted_exists(target: TurnViewTarget) -> bool {
    persisted_path(target).exists()
}

fn persisted_applied(target: TurnViewTarget) -> TurnViewState {
    let text = std::fs::read_to_string(persisted_path(target)).expect("persisted turn view state");
    let record: PersistedTargetState =
        serde_json::from_str(&text).expect("parse persisted turn view state");
    TurnViewState::from_str(&record.applied).expect("known persisted turn view state")
}

fn persisted_start_attempt(target: TurnViewTarget) -> Option<TurnStartAttempt> {
    let text = std::fs::read_to_string(persisted_path(target)).expect("persisted turn view state");
    let record: PersistedTargetState =
        serde_json::from_str(&text).expect("parse persisted turn view state");
    record.start_attempt_id.map(TurnStartAttempt)
}

fn persisted_record(
    shared: &SharedData,
    target: TurnViewTarget,
    provider: &str,
    applied: &str,
) -> PersistedTargetState {
    persisted_record_with_version(shared, target, provider, applied, PERSISTED_STATE_VERSION)
}

fn persisted_queue_record(
    shared: &SharedData,
    target: TurnViewTarget,
    provider: &str,
    applied: &str,
    identity_label: &str,
) -> PersistedTargetState {
    let mut record = persisted_record(shared, target, provider, applied);
    record.identity_label = identity_label.to_string();
    record
}

fn persisted_record_with_version(
    shared: &SharedData,
    target: TurnViewTarget,
    provider: &str,
    applied: &str,
    version: u32,
) -> PersistedTargetState {
    PersistedTargetState {
        version,
        provider: provider.to_string(),
        kind: target.kind.as_str().to_string(),
        channel_id: target.channel_id.get(),
        message_id: target.message_id.get(),
        owner_generation: 91,
        owner_turn_id: "turn-persisted".to_string(),
        applied: applied.to_string(),
        identity_label: target.kind.identity_label().to_string(),
        token_hash: Some(shared.token_hash.clone()),
        start_attempt_id: None,
        accept_attempt_id: None,
    }
}

fn write_persisted(record: &PersistedTargetState, target: TurnViewTarget) {
    let json = serde_json::to_string_pretty(record).expect("serialize persisted turn view state");
    super::super::runtime_store::atomic_write(&persisted_path(target), &json)
        .expect("write persisted turn view state");
}

fn snapshot_reactions(
    reconciler: &TurnViewReconciler,
    target: TurnViewTarget,
) -> Vec<(char, String)> {
    let mut reactions = Vec::<(char, String)>::new();
    for op in reconciler
        .ops
        .lock()
        .expect("turn view test op lock")
        .iter()
    {
        if op.target != target {
            continue;
        }
        if op.add {
            let reaction = (op.emoji, op.identity.clone());
            if !reactions.contains(&reaction) {
                reactions.push(reaction);
            }
        } else {
            reactions.retain(|reaction| *reaction != (op.emoji, op.identity.clone()));
        }
    }
    reactions
}

/// Isolate each reconciler test from the process-global `AGENTDESK_ROOT_DIR`.
/// S4-a2 gave the reconciler a persisted target store (`persist_target` /
/// `load_persisted_target`), so every `note_state` transition now resolves the
/// runtime-store root; under the #3293 guard a live/unset `AGENTDESK_ROOT_DIR`
/// falls back to a shared throwaway tempdir (#4514), so per-test isolation still
/// requires installing a test root. Acquire the crate-wide env lock (the same
/// `config::shared_test_env_lock()` every other env-mutating test serializes
/// on) for the FULL test scope, point the env at a private temp dir, and
/// restore the prior value on drop. The `MutexGuard` is held across the test's
/// `.await` points; that is sound because reconciler tests run on the default
/// current-thread `#[tokio::test]` runtime, so the future never moves threads.
struct ScopedRuntimeRoot {
    _lock: std::sync::MutexGuard<'static, ()>,
    _temp: tempfile::TempDir,
    prev: Option<std::ffi::OsString>,
}

impl Drop for ScopedRuntimeRoot {
    fn drop(&mut self) {
        unsafe {
            match self.prev.take() {
                Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
            }
        }
    }
}

#[must_use]
fn scoped_runtime_root() -> ScopedRuntimeRoot {
    let lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let prev = std::env::var_os("AGENTDESK_ROOT_DIR");
    let temp = tempfile::tempdir().expect("create temp runtime dir for reconciler test");
    unsafe {
        std::env::set_var(
            "AGENTDESK_ROOT_DIR",
            temp.path().to_str().expect("temp path must be valid utf-8"),
        );
    }
    ScopedRuntimeRoot {
        _lock: lock,
        _temp: temp,
        prev,
    }
}

async fn note_sequence(states: &[TurnViewState]) -> TurnViewReconciler {
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target();
    clear_persisted(target);
    let owner = owner(1, "a");
    for state in states {
        reconciler
            .note_state(
                &shared,
                target,
                owner.clone(),
                TurnViewIdentity::Test("intake-a"),
                *state,
                "test",
            )
            .await;
    }
    reconciler
}

#[tokio::test]
async fn sequence_start_complete_leaves_only_completed_reaction() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[TurnViewState::Pending, TurnViewState::Completed]).await;

    assert_eq!(
        snapshot_reactions(&reconciler, target()),
        vec![expected('✅', "intake-a")]
    );
}

#[tokio::test]
async fn queued_then_started_swaps_queue_marker_for_new_hourglass_without_residue() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[TurnViewState::Queued, TurnViewState::Pending]).await;

    assert_eq!(
        snapshot_reactions(&reconciler, target()),
        vec![expected('⏳', "intake-a")]
    );
    let ops = reconciler.ops();
    assert_eq!(
        ops.iter().map(|op| (op.emoji, op.add)).collect::<Vec<_>>(),
        vec![('📬', true), ('📬', false), ('⏳', true)],
        "queued promotion must remove the queue marker and add a fresh pending hourglass"
    );
}

#[tokio::test]
async fn queued_started_completed_uses_one_identity_and_leaves_checkmark() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[
        TurnViewState::Queued,
        TurnViewState::Pending,
        TurnViewState::Completed,
    ])
    .await;

    assert_eq!(
        snapshot_reactions(&reconciler, target()),
        vec![expected('✅', "intake-a")]
    );
    let ops = reconciler.ops();
    assert!(ops.iter().any(|op| !op.add && op.emoji == '⏳'));
    assert!(ops.iter().any(|op| op.add && op.emoji == '✅'));
    assert!(
        ops.iter().all(|op| op.identity == "intake-a"),
        "the queued marker adder must also own every transition removal/addition"
    );
}

#[tokio::test]
async fn queued_states_are_marker_only() {
    let _root = scoped_runtime_root();

    for (index, state, emoji) in [
        (0, TurnViewState::Queued, '📬'),
        (1, TurnViewState::QueuedMerged, '📬'),
        (2, TurnViewState::QueuedReconcile, '🔄'),
    ] {
        let reconciler = TurnViewReconciler::default();
        let shared = crate::services::discord::make_shared_data_for_tests();
        let target = target_with(100_000_000_000_121 + index, 100_000_000_000_125 + index);
        clear_persisted(target);
        reconciler
            .note_state(
                &shared,
                target,
                owner(34, "marker-only"),
                TurnViewIdentity::Test("intake-a"),
                state,
                "test_marker_only_queue_state",
            )
            .await;

        assert_eq!(
            snapshot_reactions(&reconciler, target),
            vec![expected(emoji, "intake-a")]
        );
        assert!(
            !reconciler.ops().iter().any(|op| op.add && op.emoji == '⏳'),
            "queued state {state:?} must not add an hourglass"
        );
    }
}

#[tokio::test]
async fn requeue_renotification_of_queued_target_is_coalesced_noop() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[TurnViewState::Queued, TurnViewState::Queued]).await;

    let ops = reconciler.ops();
    assert_eq!(ops.iter().filter(|op| op.emoji == '📬').count(), 1);
    assert_eq!(
        snapshot_reactions(&reconciler, target()),
        vec![expected('📬', "intake-a")]
    );
}

#[tokio::test]
async fn queue_cancel_removes_mailbox_marker() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[TurnViewState::Queued, TurnViewState::None]).await;

    let ops = reconciler.ops();
    assert!(ops.iter().any(|op| op.add && op.emoji == '📬'));
    assert!(ops.iter().any(|op| !op.add && op.emoji == '📬'));
    assert_eq!(snapshot_reactions(&reconciler, target()), Vec::new());
}

#[tokio::test]
async fn regression_4109_pre_migration_untracked_queue_markers_still_remove_reaction() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();

    // A plus without a legacy queue record is an absorption receipt and stays intact.
    for (index, emoji) in ['📬', '📥', '🔄', '➕'].into_iter().enumerate() {
        let reconciler = TurnViewReconciler::default();
        let target = target_with(
            100_000_000_000_131 + index as u64,
            100_000_000_000_135 + index as u64,
        );
        clear_persisted(target);

        let delivered = reconciler
            .note_queue_marker_removed(
                &shared,
                target,
                owner(35 + index as u64, "pre-migration-untracked"),
                TurnViewIdentity::Test("fallback-caller"),
                emoji,
                "test_pre_migration_untracked_queue_marker_clear",
            )
            .await;

        assert!(delivered);
        let expected_ops = if emoji == '➕' {
            Vec::new()
        } else {
            vec![TestReactionOp {
                target,
                emoji,
                add: false,
                identity: "fallback-caller".to_string(),
            }]
        };
        assert_eq!(reconciler.ops(), expected_ops);
        assert!(!persisted_exists(target));
        assert!(!reconciler.targets.contains_key(&target));
        assert_eq!(reconciler.target_lock_count(target), 0);
    }
}

#[tokio::test]
async fn regression_4248_start_rollback_to_queued_removes_hourglass_and_cancel_cleans() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_141, 100_000_000_000_142);
    clear_persisted(target);
    let owner = owner(37, "rollback");

    let start_attempt = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_seed_pending",
        )
        .await
        .attempt()
        .expect("pending start records an attempt");
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")]
    );
    assert_eq!(persisted_applied(target), TurnViewState::Pending);

    reconciler
        .note_start_rolled_back_to_queued(
            &shared,
            target,
            owner.clone(),
            start_attempt,
            "test_start_rolled_back_to_queued",
        )
        .await;

    let ops = reconciler.ops();
    assert_eq!(ops.len(), 3);
    assert!(!ops[1].add && ops[1].emoji == '⏳');
    assert!(ops[2].add && ops[2].emoji == '📬');
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('📬', "intake-a")]
    );
    assert_eq!(
        reconciler
            .targets
            .get(&target)
            .expect("rolled back target should remain tracked")
            .applied,
        TurnViewState::Queued
    );
    assert_eq!(persisted_applied(target), TurnViewState::Queued);

    reconciler
        .note_queue_marker_removed(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("ignored-cancel"),
            '📬',
            "test_queue_exit_after_rollback",
        )
        .await;

    assert_eq!(snapshot_reactions(&reconciler, target), Vec::new());
    assert!(!persisted_exists(target));
    assert!(!reconciler.targets.contains_key(&target));
}

#[tokio::test]
async fn regression_4049_same_generation_redispatch_stale_start_rollback_noop() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_145, 100_000_000_000_146);
    clear_persisted(target);
    let owner = owner(40, "same-generation-redispatch");

    let attempt1 = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_seed_attempt1",
        )
        .await
        .attempt()
        .expect("attempt1 recorded");
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")]
    );
    let ops_after_attempt1 = reconciler.ops().len();

    let attempt2 = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_redispatch_attempt2",
        )
        .await
        .attempt()
        .expect("attempt2 recorded");
    assert_ne!(
        attempt1, attempt2,
        "same-generation re-dispatch must mint a new start attempt"
    );
    assert_eq!(
        reconciler.ops().len(),
        ops_after_attempt1,
        "same-state re-dispatch only refreshes identity, not emoji"
    );

    reconciler
        .note_start_rolled_back_to_queued(
            &shared,
            target,
            owner,
            attempt1,
            "test_delayed_attempt1_rollback",
        )
        .await;

    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")],
        "stale rollback for attempt1 must not clobber attempt2 pending"
    );
    let current = reconciler
        .targets
        .get(&target)
        .expect("redispatched pending target should remain tracked");
    assert_eq!(current.applied, TurnViewState::Pending);
    assert_eq!(current.start_attempt, Some(attempt2));
    assert_eq!(persisted_applied(target), TurnViewState::Pending);
}

#[tokio::test]
async fn regression_4049_attempt_scoped_clear_removes_matching_pending() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_147, 100_000_000_000_148);
    clear_persisted(target);
    let owner = owner(42, "matching-clear");

    let attempt = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_seed_pending",
        )
        .await
        .attempt()
        .expect("pending start records an attempt");
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")]
    );

    reconciler
        .note_turn_cleared_if_attempt_matches(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("ignored-clear"),
            attempt,
            "test_matching_attempt_clear",
        )
        .await;

    let ops = reconciler.ops();
    assert!(ops.iter().any(|op| !op.add && op.emoji == '⏳'));
    assert_eq!(snapshot_reactions(&reconciler, target), Vec::new());
    assert!(!persisted_exists(target));
    assert!(!reconciler.targets.contains_key(&target));
}

async fn assert_stale_attempt_clear_keeps_redispatch_pending(
    target: TurnViewTarget,
    owner_suffix: &str,
    source: &'static str,
) {
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    clear_persisted(target);
    let owner = owner(43, owner_suffix);

    let attempt1 = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_seed_attempt1",
        )
        .await
        .attempt()
        .expect("attempt1 recorded");
    let attempt2 = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_redispatch_attempt2",
        )
        .await
        .attempt()
        .expect("attempt2 recorded");
    assert_ne!(attempt1, attempt2);
    let ops_after_attempt2 = reconciler.ops().len();

    reconciler
        .note_turn_cleared_if_attempt_matches(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("ignored-stale-clear"),
            attempt1,
            source,
        )
        .await;

    assert_eq!(
        reconciler.ops().len(),
        ops_after_attempt2,
        "stale attempt-scoped clear must not touch Discord"
    );
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")],
        "stale clear for attempt1 must not clobber attempt2 pending"
    );
    let current = reconciler
        .targets
        .get(&target)
        .expect("redispatched pending target should remain tracked");
    assert_eq!(current.applied, TurnViewState::Pending);
    assert_eq!(current.start_attempt, Some(attempt2));
    assert_eq!(persisted_applied(target), TurnViewState::Pending);
    assert_eq!(persisted_start_attempt(target), Some(attempt2));
}

#[tokio::test]
async fn regression_4049_dispatch_already_running_stale_clear_keeps_redispatch_pending() {
    let _root = scoped_runtime_root();
    assert_stale_attempt_clear_keeps_redispatch_pending(
        target_with(100_000_000_000_149, 100_000_000_000_150),
        "dispatch-already-running-clear",
        "race_loss_orphan_placeholder",
    )
    .await;
}

#[tokio::test]
async fn regression_4049_final_race_loss_stale_clear_keeps_redispatch_pending() {
    let _root = scoped_runtime_root();
    assert_stale_attempt_clear_keeps_redispatch_pending(
        target_with(100_000_000_000_153, 100_000_000_000_154),
        "final-race-loss-clear",
        "race_loss_message_queued",
    )
    .await;
}

#[tokio::test]
async fn regression_4049_stale_clear_after_newer_rollback_keeps_queued_marker() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_155, 100_000_000_000_156);
    clear_persisted(target);
    let owner = owner(45, "stale-clear-after-rollback");

    let attempt1 = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_seed_attempt1",
        )
        .await
        .attempt()
        .expect("attempt1 recorded");
    let attempt2 = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_redispatch_attempt2",
        )
        .await
        .attempt()
        .expect("attempt2 recorded");
    assert_ne!(attempt1, attempt2);

    reconciler
        .note_start_rolled_back_to_queued(
            &shared,
            target,
            owner.clone(),
            attempt2,
            "test_attempt2_rollback_to_queued",
        )
        .await;

    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('📬', "intake-a")]
    );
    let current = reconciler
        .targets
        .get(&target)
        .expect("rolled-back queued target should remain tracked");
    assert_eq!(current.applied, TurnViewState::Queued);
    assert_eq!(current.start_attempt, None);
    drop(current);
    assert_eq!(persisted_applied(target), TurnViewState::Queued);
    assert_eq!(persisted_start_attempt(target), None);
    let ops_after_rollback = reconciler.ops().len();

    reconciler
        .note_turn_cleared_if_attempt_matches(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("ignored-stale-clear"),
            attempt1,
            "test_delayed_attempt1_clear_after_attempt2_queued",
        )
        .await;

    assert_eq!(
        reconciler.ops().len(),
        ops_after_rollback,
        "stale attempt-scoped clear must not touch Discord after rollback to queued"
    );
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('📬', "intake-a")],
        "stale attempt1 clear must not remove the newer queued state"
    );
    let current = reconciler
        .targets
        .get(&target)
        .expect("queued target should survive stale attempt-scoped clear");
    assert_eq!(current.applied, TurnViewState::Queued);
    assert_eq!(current.start_attempt, None);
    assert_eq!(persisted_applied(target), TurnViewState::Queued);
    assert_eq!(persisted_start_attempt(target), None);
}

#[tokio::test]
async fn persisted_v1_queued_state_is_invalidated_for_reapplication() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_155, 100_000_000_000_156);
    clear_persisted(target);
    let provider = shared.provider.as_str().to_string();
    let record = persisted_queue_record(&shared, target, &provider, "queued", "intake-a");
    write_persisted(&record, target);

    let reconciler = TurnViewReconciler::default();
    reconciler
        .note_state(
            &shared,
            target,
            owner(91, "persisted"),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Queued,
            "test_v1_queue_reapply",
        )
        .await;

    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('📬', "intake-a")],
        "v1 queued records must be re-applied under the marker-only contract"
    );
    let text = std::fs::read_to_string(persisted_path(target)).expect("rewritten v4 state");
    let rewritten: PersistedTargetState = serde_json::from_str(&text).expect("parse v4 state");
    assert_eq!(rewritten.version, LIVE_QUEUED_MARKER_STATE_VERSION);
}

#[tokio::test]
async fn persisted_v2_queued_promotion_clears_legacy_set_before_pending() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_165, 100_000_000_000_166);
    clear_persisted(target);
    let provider = shared.provider.as_str().to_string();
    let mut record = persisted_record_with_version(
        &shared,
        target,
        &provider,
        "queued",
        LEGACY_QUEUED_HOURGLASS_STATE_VERSION,
    );
    record.identity_label = "intake-a".to_string();
    write_persisted(&record, target);

    let reconciler = TurnViewReconciler::default();
    reconciler
        .note_state(
            &shared,
            target,
            owner(92, "persisted"),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test_v2_queue_promotion",
        )
        .await;

    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")],
        "v2 queue promotion must remove legacy queue reactions before adding pending"
    );
    assert_eq!(
        reconciler
            .ops()
            .iter()
            .map(|op| (op.emoji, op.add))
            .collect::<Vec<_>>(),
        vec![('📬', false), ('⏳', false), ('⏳', true)]
    );
}

#[tokio::test]
async fn persisted_v1_queued_cancel_clears_legacy_marker_before_promotion() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_167, 100_000_000_000_168);
    clear_persisted(target);
    let provider = shared.provider.as_str().to_string();
    let record = persisted_queue_record(&shared, target, &provider, "queued", "intake-a");
    write_persisted(&record, target);

    let reconciler = TurnViewReconciler::default();
    reconciler
        .note_queue_marker_removed(
            &shared,
            target,
            owner(91, "persisted"),
            TurnViewIdentity::Test("ignored-current-identity"),
            '📬',
            "test_v1_queue_cancel",
        )
        .await;

    assert_eq!(
        reconciler.ops(),
        vec![TestReactionOp {
            target,
            emoji: '📬',
            add: false,
            identity: "intake-a".to_string(),
        }],
        "v1 cancellation before promotion must remove the legacy marker once with its persisted identity"
    );
    assert!(!persisted_exists(target));
}

#[tokio::test]
async fn persisted_v1_queued_generic_clear_removes_legacy_marker() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_169, 100_000_000_000_170);
    clear_persisted(target);
    let provider = shared.provider.as_str().to_string();
    let record = persisted_queue_record(&shared, target, &provider, "queued", "intake-a");
    write_persisted(&record, target);

    let reconciler = TurnViewReconciler::default();
    reconciler
        .note_turn_cleared(
            &shared,
            target,
            owner(91, "persisted"),
            TurnViewIdentity::Test("ignored-current-identity"),
            "test_v1_queue_generic_clear",
        )
        .await;

    assert_eq!(
        reconciler.ops(),
        vec![TestReactionOp {
            target,
            emoji: '📬',
            add: false,
            identity: "intake-a".to_string(),
        }],
        "v1 generic clear before promotion must remove the legacy marker once"
    );
    assert!(!persisted_exists(target));
}

#[tokio::test]
async fn regression_4049_attempt_scoped_clear_preserves_pending_without_start_attempt() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_157, 100_000_000_000_158);
    clear_persisted(target);
    let provider = shared.provider.as_str().to_string();
    let record = persisted_record(&shared, target, &provider, "pending");
    write_persisted(&record, target);

    let reconciler = TurnViewReconciler::default();
    reconciler
        .note_turn_cleared_if_attempt_matches(
            &shared,
            target,
            owner(91, "persisted"),
            TurnViewIdentity::Test("ignored-clear"),
            TurnStartAttempt(99),
            "test_pending_without_start_attempt_clear",
        )
        .await;

    assert!(
        reconciler.ops().is_empty(),
        "attempt-scoped clear without a matching pending nonce must not touch Discord"
    );
    let current = reconciler
        .targets
        .get(&target)
        .expect("pending target without nonce should survive attempt-scoped clear");
    assert_eq!(current.applied, TurnViewState::Pending);
    assert_eq!(current.start_attempt, None);
    assert_eq!(persisted_applied(target), TurnViewState::Pending);
    assert_eq!(persisted_start_attempt(target), None);
}

#[tokio::test]
async fn regression_4049_late_start_rollback_after_terminal_is_noop() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_143, 100_000_000_000_144);
    clear_persisted(target);
    let owner = owner(39, "terminal-rollback");

    let start_attempt = reconciler
        .note_turn_started_with_attempt(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            "test_seed_pending",
        )
        .await
        .attempt()
        .expect("pending start records an attempt");
    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("ignored-terminal"),
            TurnViewState::Completed,
            "test_terminal_before_rollback",
        )
        .await;
    let ops_after_terminal = reconciler.ops().len();
    let reactions_after_terminal = snapshot_reactions(&reconciler, target);

    reconciler
        .note_start_rolled_back_to_queued(
            &shared,
            target,
            owner,
            start_attempt,
            "test_late_start_rolled_back_to_queued",
        )
        .await;

    assert_eq!(
        reconciler.ops().len(),
        ops_after_terminal,
        "late rollback after terminal must not touch Discord"
    );
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        reactions_after_terminal
    );
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('✅', "intake-a")]
    );
    assert!(!persisted_exists(target));
    assert!(!reconciler.targets.contains_key(&target));
}

#[tokio::test]
async fn regression_4049_late_queued_after_started_and_cancel_are_noops() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_151, 100_000_000_000_152);
    clear_persisted(target);
    let owner = owner(41, "late-queued");

    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test",
        )
        .await;
    let ops_after_start = reconciler.ops().len();

    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("ignored-late-queued"),
            TurnViewState::Queued,
            "test",
        )
        .await;

    assert_eq!(
        reconciler.ops().len(),
        ops_after_start,
        "late queued notification after start must not touch Discord"
    );
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")]
    );
    assert!(persisted_exists(target));
    assert_eq!(
        reconciler
            .targets
            .get(&target)
            .expect("pending target should remain tracked")
            .applied,
        TurnViewState::Pending
    );

    reconciler
        .note_queue_marker_removed(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("ignored-cancel"),
            '📬',
            "test",
        )
        .await;

    assert_eq!(
        reconciler.ops().len(),
        ops_after_start,
        "queued cancel after start must not touch Discord"
    );
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")]
    );
    assert!(persisted_exists(target));
    assert_eq!(
        reconciler
            .targets
            .get(&target)
            .expect("pending target should survive queued cancel")
            .applied,
        TurnViewState::Pending
    );
}

#[tokio::test]
async fn queued_cancel_ignores_nonmatching_generation() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_161, 100_000_000_000_162);
    clear_persisted(target);
    let queued_owner = owner(43, "queued");
    let stale_cancel_owner = owner(44, "queued");

    reconciler
        .note_state(
            &shared,
            target,
            queued_owner,
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Queued,
            "test",
        )
        .await;
    let ops_after_queue = reconciler.ops().len();

    reconciler
        .note_queue_marker_removed(
            &shared,
            target,
            stale_cancel_owner,
            TurnViewIdentity::Test("ignored-cancel"),
            '📬',
            "test",
        )
        .await;

    assert_eq!(reconciler.ops().len(), ops_after_queue);
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('📬', "intake-a")]
    );
    assert!(persisted_exists(target));
    assert_eq!(
        reconciler
            .targets
            .get(&target)
            .expect("queued target should survive stale cancel")
            .applied,
        TurnViewState::Queued
    );
}

#[tokio::test]
async fn sequence_start_fail_leaves_only_failed_reaction() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[TurnViewState::Pending, TurnViewState::Failed]).await;

    assert_eq!(
        snapshot_reactions(&reconciler, target()),
        vec![expected('⚠', "intake-a")]
    );
}

#[tokio::test]
async fn sequence_start_stop_leaves_only_stopped_reaction() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[TurnViewState::Pending, TurnViewState::Stopped]).await;

    assert_eq!(
        snapshot_reactions(&reconciler, target()),
        vec![expected('🛑', "intake-a")]
    );
}

#[tokio::test]
async fn sequence_start_recover_complete_removes_hourglass_residue() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[
        TurnViewState::Pending,
        TurnViewState::None,
        TurnViewState::Completed,
    ])
    .await;

    assert_eq!(
        snapshot_reactions(&reconciler, target()),
        vec![expected('✅', "intake-a")]
    );
}

#[tokio::test]
async fn cold_clear_removes_possible_lifecycle_residue() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(100_000_000_000_301),
        MessageId::new(100_000_000_000_302),
    );
    clear_persisted(target);

    reconciler
        .note_state(
            &shared,
            target,
            owner(11, "cold-clear"),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::None,
            "test",
        )
        .await;

    let ops = reconciler.ops();
    assert!(
        ops.iter().any(|op| !op.add && op.emoji == '⏳'),
        "cold clear must issue a stale hourglass removal"
    );
    assert_eq!(snapshot_reactions(&reconciler, target), Vec::new());
}

#[tokio::test]
async fn stale_completion_after_newer_turn_started_is_ignored() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target();
    clear_persisted(target);
    let older = owner(1, "old");
    let newer = owner(2, "new");
    reconciler
        .note_state(
            &shared,
            target,
            older.clone(),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test",
        )
        .await;
    reconciler
        .note_state(
            &shared,
            target,
            newer,
            TurnViewIdentity::Test("intake-b"),
            TurnViewState::Pending,
            "test",
        )
        .await;
    reconciler
        .note_state(
            &shared,
            target,
            older,
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Completed,
            "test",
        )
        .await;

    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")]
    );
    assert_eq!(
        reconciler
            .ops()
            .iter()
            .filter(|op| op.emoji == '✅')
            .count(),
        0
    );
}

#[tokio::test]
async fn regression_3164_adder_identity_equals_remover_identity_on_thread_target() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let parent = ChannelId::new(100_000_000_000_201);
    let thread = ChannelId::new(100_000_000_000_202);
    shared.dispatch.thread_parents.insert(parent, thread);
    let target = TurnViewTarget::tui_direct_bot_anchor(thread, MessageId::new(100_000_000_000_203));
    clear_persisted(target);
    let owner = owner(7, "tui");
    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("provider-bot"),
            TurnViewState::Pending,
            "test",
        )
        .await;
    reconciler
        .note_state(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("ignored-later"),
            TurnViewState::Completed,
            "test",
        )
        .await;

    let ops = reconciler.ops();
    assert_eq!(ops.len(), 3);
    assert!(ops.iter().all(|op| op.identity == "provider-bot"));
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('✅', "provider-bot")]
    );
}

#[tokio::test]
async fn cold_terminal_uses_persisted_pending_adder_identity_after_identity_change() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(100_000_000_000_401),
        MessageId::new(100_000_000_000_402),
    );
    clear_persisted(target);
    let owner = owner(17, "persisted");
    let adder = TurnViewReconciler::default();
    adder
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("adder-bot"),
            TurnViewState::Pending,
            "test",
        )
        .await;

    let cold = TurnViewReconciler::default();
    cold.note_state(
        &shared,
        target,
        owner.clone(),
        TurnViewIdentity::Test("current-caller"),
        TurnViewState::Completed,
        "test",
    )
    .await;

    let ops = cold.ops();
    assert_eq!(ops.len(), 2);
    assert!(ops.iter().all(|op| op.identity == "adder-bot"));
    assert!(ops.iter().any(|op| !op.add && op.emoji == '⏳'));
    assert!(ops.iter().any(|op| op.add && op.emoji == '✅'));
    assert_eq!(
        snapshot_reactions(&cold, target),
        vec![expected('✅', "adder-bot")]
    );
    cold.evict_finalized(target, &owner);
}

#[tokio::test]
async fn terminal_delivery_evicts_persisted_target_and_lock() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_451, 100_000_000_000_452);
    clear_persisted(target);
    let owner = owner(19, "terminal-evict");

    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test",
        )
        .await;

    assert!(persisted_exists(target));
    assert!(reconciler.targets.contains_key(&target));
    assert_eq!(reconciler.target_lock_count(target), 1);

    reconciler
        .note_state(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("ignored-terminal"),
            TurnViewState::Completed,
            "test",
        )
        .await;

    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('✅', "intake-a")]
    );
    assert!(!persisted_exists(target));
    assert!(!reconciler.targets.contains_key(&target));
    assert_eq!(reconciler.target_lock_count(target), 0);
}

#[tokio::test]
async fn regression_4049_late_queued_after_terminal_eviction_is_noop() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_471, 100_000_000_000_472);
    clear_persisted(target);
    let owner = owner(21, "terminal-late-queued");

    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test",
        )
        .await;
    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("ignored-terminal"),
            TurnViewState::Completed,
            "test",
        )
        .await;

    assert!(!persisted_exists(target));
    assert!(!reconciler.targets.contains_key(&target));
    let ops_after_terminal = reconciler.ops().len();

    reconciler
        .note_state(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("ignored-late-queued"),
            TurnViewState::Queued,
            "test_delayed_note_message_queued",
        )
        .await;

    assert_eq!(
        reconciler.ops().len(),
        ops_after_terminal,
        "delayed queued notification after terminal eviction must not touch Discord"
    );
    assert!(
        !snapshot_reactions(&reconciler, target)
            .iter()
            .any(|(emoji, _)| *emoji == '📬'),
        "late queued notification must not re-add a queue marker next to the terminal reaction"
    );
    assert!(
        !persisted_exists(target),
        "late queued notification must not recreate persisted reconciler state"
    );
}

#[tokio::test]
async fn regression_3303_success_path_leaves_no_hourglass_residue() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[TurnViewState::Pending, TurnViewState::Completed]).await;

    assert!(
        !snapshot_reactions(&reconciler, target())
            .iter()
            .any(|(emoji, _)| *emoji == '⏳')
    );
}

#[tokio::test]
async fn concurrent_terminal_notifications_leave_exactly_one_terminal_reaction() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = TurnViewTarget::intake_user_message(
        ChannelId::new(100_000_000_000_501),
        MessageId::new(100_000_000_000_502),
    );
    clear_persisted(target);
    let owner = owner(23, "race");
    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test",
        )
        .await;

    let completed = reconciler.note_state(
        &shared,
        target,
        owner.clone(),
        TurnViewIdentity::Test("ignored-complete"),
        TurnViewState::Completed,
        "test",
    );
    let failed = reconciler.note_state(
        &shared,
        target,
        owner,
        TurnViewIdentity::Test("ignored-fail"),
        TurnViewState::Failed,
        "test",
    );
    let _ = tokio::join!(completed, failed);

    let reactions = snapshot_reactions(&reconciler, target);
    assert!(
        !reactions.iter().any(|(emoji, _)| *emoji == '⏳'),
        "pending residue must be removed"
    );
    assert_eq!(
        reactions
            .iter()
            .filter(|(emoji, _)| matches!(emoji, '✅' | '⚠' | '🛑'))
            .count(),
        1,
        "serialized terminal notifications must converge to one terminal reaction: {reactions:?}"
    );
}

#[tokio::test]
async fn queued_terminal_notification_uses_existing_lock_while_prior_terminal_evicts() {
    let _root = scoped_runtime_root();
    let reconciler = std::sync::Arc::new(TurnViewReconciler::default());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_551, 100_000_000_000_552);
    clear_persisted(target);
    let owner = owner(29, "lock-race");
    reconciler
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test",
        )
        .await;

    let held_lock = reconciler.target_lock(target);
    let held_guard = held_lock.lock().await;
    let complete_task = {
        let reconciler = std::sync::Arc::clone(&reconciler);
        let shared = std::sync::Arc::clone(&shared);
        let owner = owner.clone();
        tokio::spawn(async move {
            reconciler
                .note_state(
                    &shared,
                    target,
                    owner,
                    TurnViewIdentity::Test("ignored-complete"),
                    TurnViewState::Completed,
                    "test",
                )
                .await
        })
    };
    let fail_task = {
        let reconciler = std::sync::Arc::clone(&reconciler);
        let shared = std::sync::Arc::clone(&shared);
        tokio::spawn(async move {
            reconciler
                .note_state(
                    &shared,
                    target,
                    owner,
                    TurnViewIdentity::Test("ignored-fail"),
                    TurnViewState::Failed,
                    "test",
                )
                .await
        })
    };

    for _ in 0..50 {
        if std::sync::Arc::strong_count(&held_lock) >= 4 {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        std::sync::Arc::strong_count(&held_lock) >= 4,
        "both queued notifications must be waiting on the original target lock"
    );
    drop(held_guard);
    drop(held_lock);
    let (complete, fail) = tokio::join!(complete_task, fail_task);
    complete.expect("complete task join");
    fail.expect("fail task join");

    let reactions = snapshot_reactions(&reconciler, target);
    assert!(
        !reactions.iter().any(|(emoji, _)| *emoji == '⏳'),
        "pending residue must be removed"
    );
    assert_eq!(
        reactions
            .iter()
            .filter(|(emoji, _)| matches!(emoji, '✅' | '⚠' | '🛑'))
            .count(),
        1,
        "queued terminal notifications must stay serialized after eviction: {reactions:?}"
    );
    assert!(!persisted_exists(target));
    assert!(!reconciler.targets.contains_key(&target));
    assert_eq!(reconciler.target_lock_count(target), 0);
}

#[tokio::test]
async fn regression_4041_duplicate_transitions_are_coalesced() {
    let _root = scoped_runtime_root();
    let reconciler = note_sequence(&[
        TurnViewState::Pending,
        TurnViewState::Pending,
        TurnViewState::Completed,
        TurnViewState::Completed,
    ])
    .await;

    let ops = reconciler.ops();
    assert_eq!(
        ops.iter().filter(|op| op.add && op.emoji == '⏳').count(),
        1
    );
    assert!(ops.iter().any(|op| !op.add && op.emoji == '⏳'));
    assert_eq!(
        snapshot_reactions(&reconciler, target()),
        vec![expected('✅', "intake-a")]
    );
    assert!(!persisted_exists(target()));
    assert!(!reconciler.targets.contains_key(&target()));
    assert_eq!(reconciler.target_lock_count(target()), 0);
}

#[tokio::test]
async fn failed_queue_marker_apply_leaves_no_persisted_state() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_591, 100_000_000_000_592);
    clear_persisted(target);
    let reconciler = TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::Failed]);

    let delivery = reconciler
        .note_state_delivery(
            &shared,
            target,
            owner(29, "failed-queue-marker"),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Queued,
            "test_failed_queue_marker_apply",
        )
        .await;

    assert_eq!(delivery, TurnViewDelivery::Failed);
    assert_eq!(
        reconciler
            .ops()
            .iter()
            .map(|op| (op.emoji, op.add))
            .collect::<Vec<_>>(),
        vec![('📬', true)]
    );
    assert!(!persisted_exists(target));
}

#[tokio::test]
async fn terminal_partial_failure_restores_removed_hourglass() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_593, 100_000_000_000_594);
    clear_persisted(target);
    let starter = TurnViewReconciler::default();
    starter
        .note_state(
            &shared,
            target,
            owner(30, "partial-terminal"),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test_seed_partial_terminal",
        )
        .await;
    let reconciler = TurnViewReconciler::with_test_deliveries(vec![
        TurnViewDelivery::Delivered,
        TurnViewDelivery::Failed,
        TurnViewDelivery::Delivered,
    ]);

    let delivery = reconciler
        .note_state_delivery(
            &shared,
            target,
            owner(30, "partial-terminal"),
            TurnViewIdentity::Test("ignored-current-caller"),
            TurnViewState::Completed,
            "test_partial_terminal_apply",
        )
        .await;

    assert_eq!(delivery, TurnViewDelivery::Failed);
    assert_eq!(
        reconciler
            .ops()
            .iter()
            .map(|op| (op.emoji, op.add))
            .collect::<Vec<_>>(),
        vec![('⏳', false), ('✅', true), ('⏳', true)],
        "failed terminal add must compensate the already-removed hourglass"
    );
    assert_eq!(persisted_applied(target), TurnViewState::Pending);
}

#[tokio::test]
async fn permanent_failure_deletes_persisted_pending_and_stays_cold() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_601, 100_000_000_000_602);
    clear_persisted(target);
    let owner = owner(31, "gone");
    let starter = TurnViewReconciler::default();
    starter
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test",
        )
        .await;
    assert!(persisted_exists(target));

    let failing = TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::FailedPermanent]);
    let delivery = failing
        .note_state_delivery(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("current-caller"),
            TurnViewState::Completed,
            "test",
        )
        .await;

    assert_eq!(delivery, TurnViewDelivery::FailedPermanent);
    assert!(!persisted_exists(target));
    assert!(!failing.targets.contains_key(&target));
    assert_eq!(failing.target_lock_count(target), 0);

    let retry = TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::FailedPermanent]);
    let retry_delivery = retry
        .note_state_delivery(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("current-caller"),
            TurnViewState::Completed,
            "test",
        )
        .await;

    assert_eq!(retry_delivery, TurnViewDelivery::FailedPermanent);
    assert!(!persisted_exists(target));
    assert!(!retry.targets.contains_key(&target));
    assert_eq!(retry.target_lock_count(target), 0);
    assert!(
        retry.ops().iter().all(|op| !op.add),
        "cold retry after a permanent-gone target must not recreate terminal state"
    );
}

#[tokio::test]
async fn dispatch_parent_retry_transient_keeps_persisted_pending_and_retries() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_621, 100_000_000_000_622);
    clear_persisted(target);
    let owner = owner(33, "dispatch-parent-transient");
    let starter = TurnViewReconciler::default();
    starter
        .note_state(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            TurnViewState::Pending,
            "test",
        )
        .await;
    assert!(persisted_exists(target));

    let combined_status =
        super::super::reaction_lifecycle::test_parent_retry_failure_status(Some(403), None);
    let combined_delivery = TurnViewDelivery::from_reaction_error_status(combined_status);
    assert_ne!(combined_delivery, TurnViewDelivery::FailedPermanent);

    let retrying = TurnViewReconciler::with_test_deliveries(vec![combined_delivery]);
    let delivery = retrying
        .note_state_delivery(
            &shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("current-caller"),
            TurnViewState::Completed,
            "test",
        )
        .await;

    assert_eq!(delivery, TurnViewDelivery::Failed);
    assert!(persisted_exists(target));
    assert!(!retrying.targets.contains_key(&target));
    let ops_before_retry = retrying.ops();

    let retry_delivery = retrying
        .note_state_delivery(
            &shared,
            target,
            owner,
            TurnViewIdentity::Test("current-caller"),
            TurnViewState::Completed,
            "test",
        )
        .await;

    assert_eq!(retry_delivery, TurnViewDelivery::Delivered);
    assert!(!persisted_exists(target));
    let ops_after_retry = retrying.ops();
    assert!(ops_after_retry.len() > ops_before_retry.len());
    assert_eq!(
        ops_after_retry
            .iter()
            .filter(|op| !op.add && op.emoji == '⏳')
            .count(),
        2
    );
    assert_eq!(
        ops_after_retry
            .iter()
            .filter(|op| op.add && op.emoji == '✅')
            .count(),
        1,
        "the transient failure occurs before the terminal add; retry adds completion once"
    );
}

#[test]
fn persisted_provider_mismatch_deletes_file_and_loads_cold() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_701, 100_000_000_000_702);
    clear_persisted(target);
    let record = persisted_record(&shared, target, "codex", "pending");
    write_persisted(&record, target);

    let reconciler = TurnViewReconciler::default();
    assert!(
        reconciler
            .load_persisted_target(target, &shared, "test")
            .is_none()
    );
    assert!(!persisted_exists(target));
    assert!(!reconciler.targets.contains_key(&target));
}

#[test]
fn persisted_unknown_applied_value_deletes_file_and_loads_cold() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_711, 100_000_000_000_712);
    clear_persisted(target);
    let provider = shared.provider.as_str().to_string();
    let record = persisted_record(&shared, target, &provider, "mystery");
    write_persisted(&record, target);

    let reconciler = TurnViewReconciler::default();
    assert!(
        reconciler
            .load_persisted_target(target, &shared, "test")
            .is_none()
    );
    assert!(!persisted_exists(target));
    assert!(!reconciler.targets.contains_key(&target));
}

fn seed_queued_cleanup_target(shared: &SharedData, target: TurnViewTarget) {
    let record = persisted_record_with_version(
        shared,
        target,
        shared.provider.as_str(),
        "queued",
        LIVE_QUEUED_MARKER_STATE_VERSION,
    );
    write_persisted(&record, target);
}

fn reg_7832_seed_reactions(
    reconciler: &TurnViewReconciler,
    target: TurnViewTarget,
    identity: &str,
    reactions: &[char],
) {
    reconciler
        .ops
        .lock()
        .expect("turn view test op lock")
        .extend(reactions.iter().map(|&emoji| TestReactionOp {
            target,
            emoji,
            add: true,
            identity: identity.to_string(),
        }));
}

#[tokio::test]
async fn reg_7832_observed_busy_injection_keeps_plus_through_idle() {
    use crate::services::discord::turn_presence::supervisor::{self, tests::LiveSupervisor};
    use crate::services::tui_o::turn_mode::TestConfirmation;

    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_078_320, 100_000_000_078_321);
    let _confirmation = TestConfirmation::new(target.channel_id.get());
    let _supervisor = LiveSupervisor::new(
        shared.clone(),
        shared.provider.clone(),
        target.channel_id.get(),
    );
    assert!(supervisor::observes(
        &shared.provider,
        target.channel_id.get()
    ));
    let reconciler = &shared.turn_view_reconciler;
    assert!(
        reconciler
            .note_queue_marker_added(
                &shared,
                target,
                owner(7832, "observed-injection"),
                TurnViewIdentity::Test("injected"),
                queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
                "reg_7832_queue",
            )
            .await
    );
    reconciler
        .note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::Test("injected"),
        )
        .await;
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', "injected")],
        "a confirmed input must replace its queue marker without starting another turn"
    );
    assert!(
        reconciler
            .ops()
            .iter()
            .all(|op| !op.add || op.emoji != '⏳')
    );
    assert_eq!(reconciler.pending_injected_count(target.channel_id), 1);

    reconciler.clear_busy_injected(shared.clone(), target.channel_id, false);
    tokio::time::timeout(time::Duration::from_secs(2), async {
        while !reconciler
            .ops()
            .iter()
            .any(|op| op.target == target && op.emoji == '✅' && op.add)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the observed idle completion must run");
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', "injected"), expected('✅', "injected")]
    );
    assert!(
        reconciler.ops().iter().all(|op| op.add || op.emoji != '➕'),
        "idle must preserve the absorption receipt"
    );
}

#[tokio::test]
async fn reg_7832_unobserved_busy_injection_keeps_plus_without_hourglass() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_078_330, 100_000_000_078_331);
    assert!(!super::super::turn_presence::supervisor::observes(
        &shared.provider,
        target.channel_id.get()
    ));
    let reconciler = &shared.turn_view_reconciler;
    assert!(
        reconciler
            .note_queue_marker_added(
                &shared,
                target,
                owner(7832, "unobserved-injection"),
                TurnViewIdentity::Test("injected"),
                queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
                "reg_7832_queue",
            )
            .await
    );
    reconciler
        .note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::Test("injected"),
        )
        .await;
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', "injected")]
    );
    assert!(
        reconciler
            .ops()
            .iter()
            .all(|op| !op.add || op.emoji != '⏳')
    );
    assert_eq!(reconciler.pending_injected_count(target.channel_id), 0);
    reconciler.clear_busy_injected(shared.clone(), target.channel_id, false);
    tokio::task::yield_now().await;
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', "injected")]
    );
}

#[tokio::test]
async fn reg_7832_restart_and_dispatch_drain_preserve_absorption_plus() {
    use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;

    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_078_340, 100_000_000_078_341);
    let http = Arc::new(serenity::http::Http::new("test-token"));
    shared
        .turn_view_reconciler
        .note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::IntakeHttp(http.clone()),
        )
        .await;
    assert_eq!(
        snapshot_reactions(&shared.turn_view_reconciler, target),
        vec![expected('➕', target.kind.identity_label())]
    );

    let mut restarted = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut restarted)
        .expect("new runtime has a unique owner")
        .turn_view_reconciler = TurnViewReconciler {
        ops: shared.turn_view_reconciler.ops.clone(),
        ..TurnViewReconciler::default()
    };
    let sources = [SourceMessageQueuedGeneration::new(target.message_id, 7832)];
    super::super::queue_marker::drain_dispatched_queue_markers(
        &restarted,
        &http,
        target.channel_id,
        MessageId::new(target.message_id.get() + 1),
        &sources,
    )
    .await;
    assert!(
        restarted
            .turn_view_reconciler
            .ops()
            .iter()
            .all(|op| op.target != target || op.emoji != '➕' || op.add),
        "dispatch drain must not send any deletion of this absorption receipt"
    );
    restarted
        .turn_view_reconciler
        .note_queue_marker_removed(
            &restarted,
            target,
            owner(7832, "late-drain"),
            TurnViewIdentity::IntakeHttp(http.clone()),
            '➕',
            "reg_7832_late_legacy_drain",
        )
        .await;
    assert_eq!(
        snapshot_reactions(&restarted.turn_view_reconciler, target),
        vec![expected('➕', target.kind.identity_label())],
        "a new runtime must not interpret an untracked absorption receipt as an old queue marker"
    );
}

#[tokio::test]
async fn reg_7832_cleanup_retry_restores_observed_receipt_and_idle_completion() {
    use crate::services::discord::turn_presence::supervisor::{self, tests::LiveSupervisor};
    use crate::services::tui_o::turn_mode::TestConfirmation;

    let _root = scoped_runtime_root();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::Failed]);
    let target = target_with(100_000_000_078_380, 100_000_000_078_381);
    seed_queued_cleanup_target(&shared, target);
    let _confirmation = TestConfirmation::new(target.channel_id.get());
    let _supervisor = LiveSupervisor::new(
        shared.clone(),
        shared.provider.clone(),
        target.channel_id.get(),
    );
    assert!(supervisor::observes(
        &shared.provider,
        target.channel_id.get()
    ));
    let http = Arc::new(serenity::http::Http::new("test-token"));
    let reconciler = &shared.turn_view_reconciler;
    reconciler
        .note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::IntakeHttp(http),
        )
        .await;

    let ops = reconciler.ops();
    assert_eq!(
        ops.iter()
            .filter(|op| op.target == target && op.emoji == '📬' && !op.add)
            .count(),
        2,
        "a transient first cleanup failure must be retried"
    );
    assert_eq!(
        ops.iter()
            .filter(|op| op.target == target && op.emoji == '➕' && op.add)
            .count(),
        1
    );
    assert_eq!(reconciler.pending_injected_count(target.channel_id), 1);
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', target.kind.identity_label())]
    );

    reconciler.clear_busy_injected(shared.clone(), target.channel_id, false);
    tokio::time::timeout(time::Duration::from_secs(2), async {
        while !reconciler
            .ops()
            .iter()
            .any(|op| op.target == target && op.emoji == '✅' && op.add)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the retried receipt must remain eligible for idle completion");
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![
            expected('➕', target.kind.identity_label()),
            expected('✅', target.kind.identity_label())
        ]
    );
}

#[tokio::test]
async fn reg_7832_legacy_plus_cleanup_retries_before_receipt_and_dispatch_drain() {
    use crate::services::turn_orchestrator::SourceMessageQueuedGeneration;

    let _root = scoped_runtime_root();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::Failed]);
    let target = target_with(100_000_000_078_390, 100_000_000_078_391);
    let record = persisted_record_with_version(
        &shared,
        target,
        shared.provider.as_str(),
        "queued_merged",
        3,
    );
    write_persisted(&record, target);
    let http = Arc::new(serenity::http::Http::new("test-token"));
    let reconciler = &shared.turn_view_reconciler;
    reg_7832_seed_reactions(reconciler, target, target.kind.identity_label(), &['➕']);
    let before = reconciler.ops().len();
    reconciler
        .note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::IntakeHttp(http.clone()),
        )
        .await;
    let ops = reconciler.ops();
    let plus_ops: Vec<_> = ops[before..]
        .iter()
        .filter(|op| op.target == target && op.emoji == '➕')
        .map(|op| (op.add, op.identity.as_str()))
        .collect();
    assert_eq!(
        plus_ops,
        [
            (false, target.kind.identity_label()),
            (false, target.kind.identity_label()),
            (true, target.kind.identity_label())
        ],
        "the failed legacy removal must retain its proof for another DELETE before the new receipt"
    );
    assert!(!persisted_exists(target));
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', target.kind.identity_label())]
    );

    let before_drain = ops.len();
    let sources = [SourceMessageQueuedGeneration::new(
        target.message_id,
        record.owner_generation,
    )];
    super::super::queue_marker::drain_dispatched_queue_markers(
        &shared,
        &http,
        target.channel_id,
        MessageId::new(target.message_id.get() + 1),
        &sources,
    )
    .await;
    assert!(
        reconciler.ops()[before_drain..]
            .iter()
            .all(|op| op.target != target || op.emoji != '➕' || op.add),
        "a later same-identity drain must not delete the new absorption receipt"
    );
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', target.kind.identity_label())]
    );
}

#[tokio::test]
async fn reg_7832_cleanup_retry_limit_preserves_legacy_proof_for_later_confirmation() {
    use crate::services::discord::turn_presence::supervisor::{self, tests::LiveSupervisor};
    use crate::services::tui_o::turn_mode::TestConfirmation;

    let _root = scoped_runtime_root();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Failed,
            TurnViewDelivery::Failed,
        ]);
    let target = target_with(100_000_000_078_400, 100_000_000_078_401);
    let _confirmation = TestConfirmation::new(target.channel_id.get());
    let _supervisor = LiveSupervisor::new(
        shared.clone(),
        shared.provider.clone(),
        target.channel_id.get(),
    );
    assert!(supervisor::observes(
        &shared.provider,
        target.channel_id.get()
    ));
    let record = persisted_record_with_version(
        &shared,
        target,
        shared.provider.as_str(),
        "queued_merged",
        3,
    );
    write_persisted(&record, target);
    let http = Arc::new(serenity::http::Http::new("test-token"));
    let reconciler = &shared.turn_view_reconciler;
    reconciler
        .note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::IntakeHttp(http.clone()),
        )
        .await;
    let failed = reconciler.ops();
    assert_eq!(
        failed.len(),
        2,
        "cleanup must stop after two transient failures"
    );
    assert!(failed.iter().all(|op| op.emoji == '➕' && !op.add));
    assert!(persisted_exists(target));
    assert_eq!(reconciler.pending_injected_count(target.channel_id), 0);

    reconciler
        .note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::IntakeHttp(http),
        )
        .await;
    assert!(!persisted_exists(target));
    assert_eq!(reconciler.pending_injected_count(target.channel_id), 1);
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', target.kind.identity_label())]
    );
    let succeeded = reconciler.ops();
    assert_eq!(
        succeeded[failed.len()..]
            .iter()
            .filter(|op| op.emoji == '➕')
            .map(|op| op.add)
            .collect::<Vec<_>>(),
        [false, true],
        "a fresh confirmation must remove the retained legacy marker before adding its receipt"
    );
}

#[tokio::test]
async fn reg_7832_permanent_cleanup_failure_is_not_retried_or_registered() {
    use crate::services::discord::turn_presence::supervisor::{self, tests::LiveSupervisor};
    use crate::services::tui_o::turn_mode::TestConfirmation;

    let _root = scoped_runtime_root();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::FailedPermanent]);
    let target = target_with(100_000_000_078_410, 100_000_000_078_411);
    seed_queued_cleanup_target(&shared, target);
    let _confirmation = TestConfirmation::new(target.channel_id.get());
    let _supervisor = LiveSupervisor::new(
        shared.clone(),
        shared.provider.clone(),
        target.channel_id.get(),
    );
    assert!(supervisor::observes(
        &shared.provider,
        target.channel_id.get()
    ));
    let reconciler = &shared.turn_view_reconciler;
    reconciler
        .note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::IntakeHttp(Arc::new(serenity::http::Http::new("test-token"))),
        )
        .await;
    assert_eq!(reconciler.ops().len(), 1);
    assert_eq!(reconciler.ops()[0].emoji, '📬');
    assert!(!reconciler.ops()[0].add);
    assert_eq!(reconciler.pending_injected_count(target.channel_id), 0);
}

#[tokio::test]
async fn reg_7832_unknown_and_cold_terminal_cleanup_preserve_plus_and_clear_old_mailboxes() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    for (index, desired) in [TurnViewState::None, TurnViewState::Completed]
        .into_iter()
        .enumerate()
    {
        let reconciler = TurnViewReconciler::default();
        let target = target_with(100_000_000_078_350, 100_000_000_078_351 + index as u64);
        reg_7832_seed_reactions(&reconciler, target, "injected", &['➕', '📬', '📥']);
        assert!(
            reconciler
                .note_state(
                    &shared,
                    target,
                    owner(7832, "cold-cleanup"),
                    TurnViewIdentity::Test("injected"),
                    desired,
                    "reg_7832_cold_cleanup",
                )
                .await
        );
        let mut expected = vec![expected('➕', "injected")];
        if desired == TurnViewState::Completed {
            expected.push(self::expected('✅', "injected"));
        }
        assert_eq!(snapshot_reactions(&reconciler, target), expected);
    }
}

#[tokio::test]
async fn reg_7832_persisted_legacy_merged_versions_remove_old_plus() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    for version in [1, 2, 3] {
        let target = target_with(
            100_000_000_078_360,
            100_000_000_078_360 + u64::from(version),
        );
        let mut record = persisted_record_with_version(
            &shared,
            target,
            shared.provider.as_str(),
            "queued_merged",
            version,
        );
        record.identity_label = "legacy-intake".to_string();
        write_persisted(&record, target);
        let reconciler = TurnViewReconciler::default();
        let old_markers = if version == 2 {
            &['➕', '⏳'][..]
        } else {
            &['➕'][..]
        };
        reg_7832_seed_reactions(&reconciler, target, "legacy-intake", old_markers);
        assert!(
            reconciler
                .note_queue_marker_removed(
                    &shared,
                    target,
                    TurnViewOwner::new(record.owner_generation, record.owner_turn_id),
                    TurnViewIdentity::Test("caller"),
                    '➕',
                    "reg_7832_legacy_merged_drain",
                )
                .await
        );
        assert!(
            snapshot_reactions(&reconciler, target).is_empty(),
            "version {version}"
        );
        assert!(!persisted_exists(target), "version {version}");
    }
}

#[tokio::test]
async fn reg_7832_waiting_input_uses_soon_then_turn_start_uses_hourglass() {
    let content = format!(
        "📬 **메시지 대기 중**\n{}",
        super::super::formatting::PLACEHOLDER_PROBE_MARKER
    );
    assert!(super::super::placeholder_sweeper::is_message_still_placeholder(&content));
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_078_370, 100_000_000_078_371);
    let http = Arc::new(serenity::http::Http::new("test-token"));
    assert!(
        note_intake_queue_marker_added_current(
            &shared,
            &http,
            target.channel_id,
            target.message_id,
            queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
            "reg_7832_waiting",
        )
        .await
    );
    assert_eq!(
        snapshot_reactions(&shared.turn_view_reconciler, target),
        vec![expected('📬', target.kind.identity_label())]
    );
    assert!(
        note_intake_turn_started_current(
            &shared,
            &http,
            target.channel_id,
            target.message_id,
            "reg_7832_started",
        )
        .await
    );
    assert_eq!(
        snapshot_reactions(&shared.turn_view_reconciler, target),
        vec![expected('⏳', target.kind.identity_label())]
    );
    assert!(
        shared
            .turn_view_reconciler
            .ops()
            .iter()
            .all(|op| !op.add || !['➕', '📥'].contains(&op.emoji))
    );
}

#[path = "previous_v3_reader_tests.rs"]
mod previous_v3_reader;

mod accept_pending_cases {
    //! The early ⏳ is taken over by a start, else settled back to 📬 or cleared after the handoff.

    use super::*;

    impl TurnViewReconciler {
        fn accept_pending_recorded(&self, target: TurnViewTarget) -> Option<TurnStartAttempt> {
            self.accept_pending.get(&target).map(|entry| *entry)
        }
    }

    fn shared_at(generation: u64) -> Arc<SharedData> {
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .expect("new runtime has a unique owner")
            .restart
            .current_generation = generation;
        shared
    }

    fn hourglass_adds(reconciler: &TurnViewReconciler, target: TurnViewTarget) -> usize {
        reconciler
            .ops()
            .iter()
            .filter(|op| op.target == target && op.add && op.emoji == '⏳')
            .count()
    }

    #[tokio::test]
    async fn accept_pending_start_takes_attempt_without_second_add_and_settle_is_noop() {
        let _root = scoped_runtime_root();
        let shared = shared_at(51);
        let reconciler = TurnViewReconciler::default();
        let target = target_with(100_000_000_000_801, 100_000_000_000_802);
        clear_persisted(target);

        let early = reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("an untouched target takes the early ⏳");
        assert_eq!(reconciler.accept_pending_recorded(target), Some(early));
        assert_eq!(
            snapshot_reactions(&reconciler, target),
            vec![expected('⏳', "intake-a")]
        );

        // The start site re-notes Pending under the same message owner.
        let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, 51);
        let started = reconciler
            .note_turn_started_with_attempt(
                &shared,
                target,
                owner,
                TurnViewIdentity::Test("intake-b"),
                "queued_replay_input_started",
            )
            .await;
        assert!(started.delivered());
        assert_ne!(
            started.attempt(),
            Some(early),
            "the start takes a fresh attempt"
        );
        assert_eq!(hourglass_adds(&reconciler, target), 1, "no second ⏳ add");

        let settled = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(true), "settle")
            .await;
        assert_eq!(
            settled,
            AcceptSettle::Nothing,
            "a started turn keeps its ⏳"
        );
        assert_eq!(reconciler.ops().len(), 1);
        assert_eq!(reconciler.accept_pending_recorded(target), None);
        assert_eq!(persisted_applied(target), TurnViewState::Pending);
    }

    #[tokio::test]
    async fn untaken_accept_pending_rolls_back_to_mailbox_while_owner_holds_input() {
        let _root = scoped_runtime_root();
        let shared = shared_at(52);
        let reconciler = TurnViewReconciler::default();
        let target = target_with(100_000_000_000_811, 100_000_000_000_812);
        clear_persisted(target);

        reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳");
        let settled = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(true), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Settled);
        let ops = reconciler.ops();
        assert_eq!(ops.len(), 3);
        assert!(!ops[1].add && ops[1].emoji == '⏳');
        assert!(ops[2].add && ops[2].emoji == '📬');
        assert_eq!(
            snapshot_reactions(&reconciler, target),
            vec![expected('📬', "intake-a")]
        );
        assert_eq!(persisted_applied(target), TurnViewState::Queued);
    }

    #[tokio::test]
    async fn untaken_accept_pending_clears_once_input_left_the_queue() {
        let _root = scoped_runtime_root();
        let shared = shared_at(53);
        let reconciler = TurnViewReconciler::default();
        let target = target_with(100_000_000_000_821, 100_000_000_000_822);
        clear_persisted(target);

        reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳");
        let settled = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(false), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Settled);
        assert_eq!(snapshot_reactions(&reconciler, target), Vec::new());
        assert!(!persisted_exists(target));
        assert!(!reconciler.targets.contains_key(&target));
    }

    #[tokio::test]
    async fn accept_pending_leaves_an_existing_turn_view_alone() {
        let _root = scoped_runtime_root();
        let shared = shared_at(54);
        let reconciler = TurnViewReconciler::default();
        let target = target_with(100_000_000_000_831, 100_000_000_000_832);
        clear_persisted(target);
        let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, 54);
        reconciler
            .note_queue_marker_added(
                &shared,
                target,
                owner,
                TurnViewIdentity::Test("intake-a"),
                '📬',
                "queued",
            )
            .await;

        let early = reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await;

        assert_eq!(early, None);
        assert_eq!(hourglass_adds(&reconciler, target), 0);
        assert_eq!(
            snapshot_reactions(&reconciler, target),
            vec![expected('📬', "intake-a")]
        );
    }

    #[tokio::test]
    async fn restart_leftover_accept_pending_settles_under_the_new_generation() {
        let _root = scoped_runtime_root();
        let target = target_with(100_000_000_000_841, 100_000_000_000_842);
        clear_persisted(target);
        let before = TurnViewReconciler::default();
        before
            .note_accept_pending(
                &shared_at(60),
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳ before the restart");

        // The restart loses the in-memory record; the persisted Pending stays.
        let after = TurnViewReconciler::default();
        let settled = after
            .settle_accept_pending(&shared_at(61), target, std::future::ready(false), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Settled);
        let ops = after.ops();
        assert_eq!(ops.len(), 1);
        assert!(!ops[0].add && ops[0].emoji == '⏳');
        assert!(!persisted_exists(target));
    }

    #[tokio::test]
    async fn restart_leftover_taken_over_by_a_new_start_is_not_settled() {
        let _root = scoped_runtime_root();
        let target = target_with(100_000_000_000_851, 100_000_000_000_852);
        clear_persisted(target);
        TurnViewReconciler::default()
            .note_accept_pending(
                &shared_at(62),
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳ before the restart");

        let shared = shared_at(63);
        let after = TurnViewReconciler::default();
        let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, 63);
        after
            .note_turn_started_with_attempt(
                &shared,
                target,
                owner,
                TurnViewIdentity::Test("intake-a"),
                "queued_replay_input_started",
            )
            .await;
        let settled = after
            .settle_accept_pending(&shared, target, std::future::ready(false), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Nothing);
        assert_eq!(
            after.ops().len(),
            0,
            "the transfer reuses the ⏳ and nothing is removed"
        );
        assert_eq!(persisted_applied(target), TurnViewState::Pending);
    }

    #[tokio::test]
    async fn ordinary_start_without_accept_pending_is_never_settled() {
        let _root = scoped_runtime_root();
        let shared = shared_at(64);
        let reconciler = TurnViewReconciler::default();
        let target = target_with(100_000_000_000_861, 100_000_000_000_862);
        clear_persisted(target);
        let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, 64);
        reconciler
            .note_turn_started_with_attempt(
                &shared,
                target,
                owner,
                TurnViewIdentity::Test("intake-a"),
                "intake_start",
            )
            .await;

        let settled = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(false), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Nothing);
        assert_eq!(
            snapshot_reactions(&reconciler, target),
            vec![expected('⏳', "intake-a")]
        );
    }

    fn persisted_accept(target: TurnViewTarget) -> Option<u64> {
        let text =
            std::fs::read_to_string(persisted_path(target)).expect("persisted turn view state");
        let record: PersistedTargetState =
            serde_json::from_str(&text).expect("parse persisted turn view state");
        record.accept_attempt_id
    }

    #[tokio::test]
    async fn the_early_mark_is_persisted_until_a_start_takes_the_attempt() {
        let _root = scoped_runtime_root();
        let shared = shared_at(70);
        let reconciler = TurnViewReconciler::default();
        let target = target_with(100_000_000_000_871, 100_000_000_000_872);
        clear_persisted(target);

        let early = reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳");
        assert_eq!(persisted_accept(target), Some(early.get()));

        let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, 70);
        reconciler
            .note_turn_started_with_attempt(
                &shared,
                target,
                owner,
                TurnViewIdentity::Test("intake-a"),
                "intake_start",
            )
            .await;
        assert_eq!(
            persisted_accept(target),
            None,
            "a started turn is no early ⏳"
        );
    }

    /// After a restart only a persisted early mark is settled; an ordinary start's Pending of
    /// the older generation stays.
    #[tokio::test]
    async fn an_older_generations_ordinary_start_is_never_settled_after_restart() {
        let _root = scoped_runtime_root();
        let target = target_with(100_000_000_000_881, 100_000_000_000_882);
        clear_persisted(target);
        let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, 71);
        TurnViewReconciler::default()
            .note_turn_started_with_attempt(
                &shared_at(71),
                target,
                owner,
                TurnViewIdentity::Test("intake-a"),
                "intake_start",
            )
            .await;

        let after = TurnViewReconciler::default();
        let settled = after
            .settle_accept_pending(&shared_at(72), target, std::future::ready(false), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Nothing);
        assert_eq!(after.ops().len(), 0);
        assert_eq!(persisted_applied(target), TurnViewState::Pending);
    }

    /// A recoverable clear failure keeps the record and the retry within the same settle
    /// clears the ⏳.
    #[tokio::test]
    async fn a_failed_clear_is_retried_until_it_lands() {
        let _root = scoped_runtime_root();
        let shared = shared_at(73);
        let reconciler = TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Failed,
        ]);
        let target = target_with(100_000_000_000_891, 100_000_000_000_892);
        clear_persisted(target);
        reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳");

        let settled = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(false), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Settled);
        assert_eq!(snapshot_reactions(&reconciler, target), Vec::new());
        assert_eq!(reconciler.accept_pending_recorded(target), None);
        assert!(!persisted_exists(target));
    }

    /// Every try failing keeps the record, so a later settle still clears; a rollback whose
    /// first removal failed lands on the retry.
    #[tokio::test]
    async fn a_settle_that_keeps_failing_leaves_the_record_for_the_next() {
        let _root = scoped_runtime_root();
        let shared = shared_at(74);
        let reconciler = TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Failed,
            TurnViewDelivery::Failed,
            TurnViewDelivery::Failed,
        ]);
        let target = target_with(100_000_000_000_901, 100_000_000_000_902);
        clear_persisted(target);
        let early = reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳");

        let kept = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(true), "settle")
            .await;
        assert_eq!(kept, AcceptSettle::Kept);
        assert_eq!(reconciler.accept_pending_recorded(target), Some(early));
        assert_eq!(persisted_applied(target), TurnViewState::Pending);

        let settled = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(true), "settle")
            .await;
        assert_eq!(settled, AcceptSettle::Settled);
        assert_eq!(
            snapshot_reactions(&reconciler, target),
            vec![expected('📬', "intake-a")]
        );
    }

    /// A start that took the attempt before the retry keeps its ⏳.
    #[tokio::test]
    async fn a_start_before_the_retry_keeps_its_hourglass() {
        let _root = scoped_runtime_root();
        let shared = shared_at(75);
        let reconciler = TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Failed,
            TurnViewDelivery::Failed,
            TurnViewDelivery::Failed,
        ]);
        let target = target_with(100_000_000_000_911, 100_000_000_000_912);
        clear_persisted(target);
        reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳");
        let kept = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(false), "settle")
            .await;
        assert_eq!(kept, AcceptSettle::Kept);
        // Every clear failed, so the ⏳ is still on; the op log alone would read it as removed.
        let after_kept = reconciler.ops().len();

        let owner = TurnViewOwner::for_message(target.channel_id, target.message_id, 75);
        reconciler
            .note_turn_started_with_attempt(
                &shared,
                target,
                owner,
                TurnViewIdentity::Test("intake-a"),
                "queued_replay_input_started",
            )
            .await;
        let settled = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(false), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Nothing);
        assert_eq!(
            reconciler.ops().len(),
            after_kept,
            "no op touched the started ⏳"
        );
    }

    /// A rollback whose 📬 add failed puts the ⏳ back; the retry rolls it back for good.
    #[tokio::test]
    async fn a_rollback_whose_mailbox_add_failed_is_retried() {
        let _root = scoped_runtime_root();
        let shared = shared_at(76);
        let reconciler = TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Delivered,
            TurnViewDelivery::Failed,
            TurnViewDelivery::Delivered,
        ]);
        let target = target_with(100_000_000_000_921, 100_000_000_000_922);
        clear_persisted(target);
        reconciler
            .note_accept_pending(
                &shared,
                target,
                TurnViewIdentity::Test("intake-a"),
                "accept",
            )
            .await
            .expect("early ⏳");

        let settled = reconciler
            .settle_accept_pending(&shared, target, std::future::ready(true), "settle")
            .await;

        assert_eq!(settled, AcceptSettle::Settled);
        let ops = reconciler.ops();
        assert_eq!(
            ops.len(),
            6,
            "add, remove, failed 📬, compensating ⏳, remove, 📬"
        );
        assert_eq!(
            snapshot_reactions(&reconciler, target),
            vec![expected('📬', "intake-a")]
        );
        assert_eq!(persisted_applied(target), TurnViewState::Queued);
    }
}

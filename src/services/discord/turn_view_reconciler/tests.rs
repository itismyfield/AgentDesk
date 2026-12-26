use super::serenity::{ChannelId, MessageId};
use super::*;
use crate::services::discord::turn_presence::supervisor::{self, tests::LiveSupervisor};
use crate::services::tui_o::turn_mode::TestConfirmation;

fn target() -> TurnViewTarget {
    target_with(100_000_000_000_001, 100_000_000_000_101)
}
fn target_with(channel_id: u64, message_id: u64) -> TurnViewTarget {
    TurnViewTarget::intake_user_message(ChannelId::new(channel_id), MessageId::new(message_id))
}
fn owner(generation: u64, suffix: &str) -> TurnViewOwner {
    TurnViewOwner::new(generation, format!("turn-{suffix}"))
}

#[tokio::test]
async fn intake_reaction_futures_keep_small_inline_frames() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let view = &shared.turn_view_reconciler;
    let target = target();
    let future_sizes = [
        #[cfg(unix)]
        (
            "accept",
            std::mem::size_of_val(&view.note_accept_pending(&shared, target, "frame_budget")),
        ),
        (
            "queued",
            std::mem::size_of_val(&view.note_queue_marker_added(
                &shared,
                target,
                owner(1, "queued"),
                TurnViewIdentity::IntakeShared,
                '📬',
                "frame_budget",
            )),
        ),
        (
            "started",
            std::mem::size_of_val(&view.note_turn_started_with_attempt(
                &shared,
                target,
                owner(1, "started"),
                TurnViewIdentity::IntakeShared,
                "frame_budget",
            )),
        ),
        (
            "untracked",
            std::mem::size_of_val(&view.note_untracked_reaction_added(
                &shared,
                target,
                TurnViewIdentity::IntakeShared,
                '➕',
                "frame_budget",
            )),
        ),
    ];
    for (path, bytes) in future_sizes {
        assert!(bytes <= 1024, "intake {path} future frame: {bytes} bytes");
    }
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

fn read_persisted(target: TurnViewTarget) -> PersistedTargetState {
    let text = std::fs::read_to_string(persisted_path(target)).expect("persisted turn view state");
    serde_json::from_str(&text).expect("parse persisted turn view state")
}

fn persisted_applied(target: TurnViewTarget) -> TurnViewState {
    TurnViewState::from_str(&read_persisted(target).applied)
        .expect("known persisted turn view state")
}

fn persisted_start_attempt(target: TurnViewTarget) -> Option<TurnStartAttempt> {
    read_persisted(target)
        .start_attempt_id
        .map(TurnStartAttempt)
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
        classifier_abort_attempt_id: None,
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

#[must_use]
fn scoped_runtime_root() -> crate::config::TestRuntimeRootGuard {
    crate::config::TestRuntimeRootGuard::new()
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
async fn native_direct_injection_stays_pending_until_join_and_never_shows_mailbox() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::cutover::test_override::force_channels;

    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let view = &shared.turn_view_reconciler;
    let target = target();
    let (channel, message) = (target.channel_id, target.message_id);
    let _owned = force_channels(&[(channel.get(), ClaudeTui)]);
    let visible = || snapshot_reactions(view, target);
    let only = |emoji| vec![expected(emoji, target.kind.identity_label())];
    let injected = || {
        view.note_confirmed_injection(
            &shared,
            &shared.provider,
            target,
            TurnViewIdentity::IntakeShared,
        )
    };
    let owner = TurnViewOwner::for_message(channel, message, shared.restart.current_generation);
    assert!(
        view.note_turn_started(
            &shared,
            target,
            owner,
            TurnViewIdentity::IntakeShared,
            "intake"
        )
        .await
    );
    assert_eq!(visible(), only('⏳'));
    injected().await;
    assert_eq!(visible(), only('⏳'));
    view.confirm_joined(&shared, channel.get(), message.get())
        .await;
    assert_eq!(visible(), only('➕'));
    assert!(!persisted_exists(target));
    injected().await;
    assert_eq!(visible(), only('➕'));
    assert!(!view.ops().iter().any(|op| op.add && op.emoji == '📬'));
    assert!(
        view.native_marker(&shared, channel, message, TurnViewState::Completed)
            .await
            .delivered()
    );
    assert_eq!(visible(), only('✅'));
    assert!(!persisted_exists(target));
}

#[tokio::test]
async fn native_return_requires_queue_custody_and_replaces_joined_even_after_restart() {
    use crate::services::turn_orchestrator::queued_head::{
        root_test_support::human, v2_types::InputLocation,
    };
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    for cold in [false, true] {
        let target = target_with(
            target().channel_id.get(),
            target().message_id.get() + u64::from(cold),
        );
        let (channel, message) = (target.channel_id, target.message_id);
        let first = TurnViewReconciler::default();
        first
            .confirm_joined(&shared, channel.get(), message.get())
            .await;
        assert!(!persisted_exists(target));
        let reopened = TurnViewReconciler::default();
        let view = if cold { &reopened } else { &first };
        let mailbox = shared.mailbox(channel);
        let persistence = shared.queue_persistence_context(&shared.provider);
        mailbox
            .v2_ensure_channel(&persistence, channel)
            .await
            .unwrap();
        let before = view.ops().len();
        view.native_marker(&shared, channel, message, TurnViewState::Queued)
            .await;
        assert_eq!(view.ops().len(), before);
        crate::services::turn_orchestrator::test_support::admit_v2_fixture(
            &mailbox,
            channel,
            human(message.get(), 1, "returned"),
            &persistence,
        )
        .await
        .unwrap();
        assert!(mailbox.v2_input_location(message.get()).await == Ok(InputLocation::Queued));
        assert!(
            view.native_marker(&shared, channel, message, TurnViewState::Queued)
                .await
                .delivered()
        );
        assert_eq!(persisted_applied(target), TurnViewState::Queued);
        assert!(
            view.ops()
                .iter()
                .any(|op| op.target == target && op.emoji == '➕' && !op.add)
        );
        let owner = TurnViewOwner::for_message(channel, message, shared.restart.current_generation);
        let start = view
            .note_turn_started_with_attempt(
                &shared,
                target,
                owner,
                TurnViewIdentity::IntakeShared,
                "returned_start",
            )
            .await;
        assert!(start.attempt().is_some());
        assert_eq!(
            snapshot_reactions(view, target),
            vec![expected('⏳', target.kind.identity_label())]
        );
        assert!(
            view.native_marker(&shared, channel, message, TurnViewState::Completed)
                .await
                .delivered()
        );
        assert_eq!(
            snapshot_reactions(view, target),
            vec![expected('✅', target.kind.identity_label())]
        );
        assert!(!persisted_exists(target));
    }
}

#[tokio::test]
async fn native_clear_removes_only_cancelled_intake_marks() {
    use crate::domain::provider::ProviderKind;
    let _root = scoped_runtime_root();
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        let mut shared = crate::services::discord::make_shared_data_for_tests();
        Arc::get_mut(&mut shared).unwrap().provider = provider;
        native_clear_marks(&shared).await;
    }
}

async fn native_clear_marks(shared: &SharedData) {
    let view = &shared.turn_view_reconciler;
    let offset = u64::from(shared.provider == crate::domain::provider::ProviderKind::Codex) * 100;
    let first = target_with(
        target().channel_id.get() + offset,
        target().message_id.get() + offset,
    );
    let at = |offset| target_with(first.channel_id.get(), first.message_id.get() + offset);
    let joined = at(0);
    let queued = at(1);
    let completed = at(2);
    let stopped = at(3);
    let successor = at(4);
    let failed = at(5);
    let ordinary = at(6);
    let thread = target_with(first.channel_id.get() + 1, first.message_id.get() + 7);
    crate::services::channel_roles::config_projection::remember_thread_parent(
        thread.channel_id,
        first.channel_id,
    );
    let generation = shared.restart.current_generation;
    let note = |target: TurnViewTarget, state, source| {
        view.note_state(
            shared,
            target,
            TurnViewOwner::for_message(target.channel_id, target.message_id, generation),
            TurnViewIdentity::IntakeShared,
            state,
            source,
        )
    };
    for target in [joined, queued, successor, ordinary, thread] {
        assert!(note(target, TurnViewState::Queued, "fixture").await);
    }
    for target in [joined, ordinary, thread] {
        view.confirm_joined(shared, target.channel_id.get(), target.message_id.get())
            .await;
    }
    assert!(
        view.native_marker(
            shared,
            completed.channel_id,
            completed.message_id,
            TurnViewState::Completed
        )
        .await
        .delivered()
    );
    assert!(
        view.native_marker(
            shared,
            stopped.channel_id,
            stopped.message_id,
            TurnViewState::Stopped
        )
        .await
        .delivered()
    );
    assert!(note(failed, TurnViewState::Pending, "fixture").await);
    assert!(note(failed, TurnViewState::Failed, "fixture").await);
    let markers = |target| {
        snapshot_reactions(view, target)
            .into_iter()
            .map(|(emoji, _)| emoji)
            .collect::<Vec<_>>()
    };
    assert_eq!(markers(joined), vec!['➕']);
    assert_eq!(markers(queued), vec!['📬']);
    assert_eq!(markers(completed), vec!['✅']);
    assert_eq!(markers(stopped), vec!['🛑']);
    assert_eq!(markers(failed), vec!['⚠']);
    assert_eq!(markers(thread), vec!['➕']);
    assert!(note(ordinary, TurnViewState::None, "native_cancelled_release").await);
    assert_eq!(markers(ordinary), vec!['➕']);
    for target in [joined, queued, completed, stopped, failed] {
        assert!(note(target, TurnViewState::None, "native_clear_cancelled").await);
    }
    for target in [joined, queued] {
        assert!(
            markers(target).is_empty(),
            "{target:?}: {:?}",
            markers(target)
        );
        assert!(!persisted_exists(target));
    }
    assert_eq!(markers(completed), vec!['✅']);
    assert_eq!(markers(stopped), vec!['🛑']);
    assert_eq!(markers(failed), vec!['⚠']);
    assert_eq!(markers(successor), vec!['📬']);
    assert!(
        view.note_state(
            shared,
            successor,
            TurnViewOwner::for_message(successor.channel_id, successor.message_id, generation + 1),
            TurnViewIdentity::IntakeShared,
            TurnViewState::Pending,
            "successor",
        )
        .await
    );
    assert!(note(successor, TurnViewState::None, "native_clear_cancelled").await);
    assert_eq!(markers(successor), vec!['⏳']);
    assert_eq!(markers(ordinary), vec!['➕']);
    assert_eq!(markers(thread), vec!['➕']);
    assert!(note(thread, TurnViewState::None, "native_clear_cancelled").await);
    assert!(markers(thread).is_empty());
    assert_eq!(markers(ordinary), vec!['➕']);
}

#[tokio::test]
async fn queued_started_completed_uses_one_identity_and_leaves_checkmark() {
    use TurnViewState::{Completed, Pending, Queued};
    let _root = scoped_runtime_root();
    for (states, final_emoji) in [
        (&[Queued, Pending][..], '⏳'),
        (&[Queued, Pending, Completed][..], '✅'),
    ] {
        let reconciler = note_sequence(states).await;
        assert_eq!(
            snapshot_reactions(&reconciler, target()),
            vec![expected(final_emoji, "intake-a")]
        );
        let ops = reconciler.ops();
        let changes: Vec<_> = ops.iter().map(|op| (op.emoji, op.add)).collect();
        let mut expected = vec![('📬', true), ('📬', false), ('⏳', true)];
        if final_emoji == '✅' {
            expected.extend([('⏳', false), ('✅', true)]);
        }
        assert_eq!(changes, expected);
        assert!(ops.iter().all(|op| op.identity == "intake-a"));
    }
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
        let notifications = if state == TurnViewState::Queued { 2 } else { 1 };
        for _ in 0..notifications {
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
        }
        assert_eq!(
            snapshot_reactions(&reconciler, target),
            vec![expected(emoji, "intake-a")]
        );
        let ops = reconciler.ops();
        assert_eq!(ops.len(), 1, "queued state {state:?} is applied only once");
        assert_eq!((ops[0].emoji, ops[0].add), (emoji, true));
    }
}

#[tokio::test]
async fn intake_reaction_ack_is_the_actual_first_http_success_for_one_original() {
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use std::sync::atomic::AtomicU16;
    use tokio::sync::Notify;
    use tracing::instrument::WithSubscriber;

    #[derive(Clone, Default)]
    struct Log(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let root = scoped_runtime_root();
    let effects = Arc::new(AtomicU64::new(0));
    let (seen, respond) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let reject = Arc::new(AtomicU16::new(0));
    let (thread, parent, fallback_message) = (
        ChannelId::new(100_000_000_000_196),
        ChannelId::new(100_000_000_000_197),
        MessageId::new(100_000_000_000_198),
    );
    let app = axum::Router::new().fallback({
        let (effects, seen, respond, reject) = (
            effects.clone(),
            seen.clone(),
            respond.clone(),
            reject.clone(),
        );
        move |method: Method, uri: Uri| {
            let (effects, seen, respond, reject) = (
                effects.clone(),
                seen.clone(),
                respond.clone(),
                reject.clone(),
            );
            async move {
                let prior = effects.fetch_add(1, Ordering::SeqCst);
                if prior == 0 {
                    assert_eq!(method, Method::PUT);
                    seen.notify_one();
                    respond.notified().await;
                }
                if method == Method::GET && uri.path().ends_with(&format!("/channels/{thread}")) {
                    return axum::Json(serde_json::json!({
                        "id": thread.to_string(),
                        "type": 11,
                        "guild_id": "1",
                        "parent_id": parent.to_string(),
                        "name": "mock-thread",
                    }))
                    .into_response();
                }
                if method == Method::PUT {
                    let status = if uri
                        .path()
                        .contains(&format!("/channels/{thread}/messages/"))
                    {
                        404
                    } else {
                        reject.swap(0, Ordering::SeqCst)
                    };
                    if let Ok(status) = StatusCode::from_u16(status) {
                        return (
                            status,
                            axum::Json(serde_json::json!({"code": 0, "message": "mock rejected"})),
                        )
                            .into_response();
                    }
                }
                StatusCode::NO_CONTENT.into_response()
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    );
    let reconciler = TurnViewReconciler::default();
    reconciler.use_test_reaction_http(http.clone());
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_192, 100_000_000_000_193);
    let follower = 100_000_000_000_194;
    let owner = owner(99, "ack");
    let logs = Log::default();
    let inspect = || String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer({
            let logs = logs.clone();
            move || logs.clone()
        })
        .finish();
    tokio::time::timeout(time::Duration::from_secs(5), async {
        let start = |target| reconciler.note_turn_started_with_attempt(
            &shared, target, owner.clone(), TurnViewIdentity::Test("ack"), "test_ack",
        );
        let original = crate::logging::intake_stage::merged(
            target.message_id.get(), vec![follower], start(target),
        );
        tokio::pin!(original);
        tokio::select! {
            () = seen.notified() => {}
            ready = &mut original => panic!("PUT returned before its response: {}", ready.delivered()),
        }
        assert_eq!(effects.load(Ordering::SeqCst), 1);
        assert!(!inspect().contains("stage=reaction_ack "));
        let lock = reconciler.existing_target_lock(target).expect("target serialized during PUT");
        assert!(lock.try_lock().is_err());
        respond.notify_one();
        assert!(original.await.delivered());
        assert!(start(target).await.delivered());
        assert_eq!(effects.load(Ordering::SeqCst), 1);
        assert!(inspect().contains("result=already_visible"));
        assert!(start(target_with(
            target.channel_id.get(),
            super::super::INTERNAL_MESSAGE_ID_START,
        )).await.delivered());
        assert_eq!(effects.load(Ordering::SeqCst), 1);

        let failed = target_with(target.channel_id.get(), follower + 1);
        reject.store(403, Ordering::SeqCst);
        assert!(!start(failed).await.delivered());
        assert!(inspect().contains("result=forbidden"));

        reject.store(400, Ordering::SeqCst);
        assert!(!reconciler.note_state(
            &shared, target, owner.clone(), TurnViewIdentity::Test("ack"),
            TurnViewState::Completed, "test_compensated_ack",
        ).await);
        assert_eq!(effects.load(Ordering::SeqCst), 7, "reaction writes and parent lookups after both rejections");
        assert_eq!(persisted_applied(target), TurnViewState::Pending);

        let recorded = inspect();
        let acks: Vec<_> = recorded.lines().filter(|line| line.contains("stage=reaction_ack ")).collect();
        assert_eq!(acks.len(), 1, "no ACK for reuse, failure, synthetic or compensation: {recorded}");
        assert!(acks[0].contains(&format!("msg_id={} ", target.message_id.get())));
        assert!(acks[0].contains(&format!("channel_id={} ", target.channel_id.get())));
        assert!(acks[0].contains(&format!("target_channel_id={} ", target.channel_id.get())));
        assert!(acks[0].contains("emoji=⏳ result=success"));
        assert_eq!(recorded.lines().filter(|line| line.contains("stage=reaction_attempt ")).count(), 2);
        assert_eq!(recorded.lines().filter(|line| line.contains("stage=hourglass ")).count(), 1);
        assert!(!acks[0].contains(&format!("msg_id={follower} ")));

        reaction_lifecycle::try_add_reaction_raw_detailed(
            &http, thread, fallback_message, '➕', "test_ack_parent",
        ).await.unwrap();
        assert_eq!(effects.load(Ordering::SeqCst), 10, "failed PUT, parent GET, successful PUT");
        let recorded = inspect();
        let original = format!("msg_id={fallback_message} ");
        let parent_line = format!("channel_id={thread} target_channel_id={parent}");
        let fallback: Vec<_> = recorded.lines().filter(|line| line.contains(&original)).collect();
        assert!(fallback.iter().any(|line| line.contains("stage=reaction_parent_lookup ") && line.contains("result=found") && line.contains(&parent_line)));
        let acknowledgements: Vec<_> = fallback.into_iter().filter(|line| line.contains("stage=reaction_ack ")).collect();
        assert_eq!(acknowledgements.len(), 1);
        assert!(acknowledgements[0].contains(&parent_line));
        let before = effects.load(Ordering::SeqCst);
        assert!(!reconciler.native_marker(&shared, thread, fallback_message, TurnViewState::Completed).await.delivered());
        assert_eq!(effects.load(Ordering::SeqCst), before + 1, "native completion must stay on the thread");

        assert!(reconciler.native_marker(&shared, target.channel_id, target.message_id, TurnViewState::Completed).await.delivered());
        let after_done = effects.load(Ordering::SeqCst);
        reconciler.confirm_joined(&shared, target.channel_id.get(), target.message_id.get()).await;
        let _owned = crate::services::tui_o::cutover::test_override::force_channels(&[
            (target.channel_id.get(), crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui),
        ]);
        reconciler.note_confirmed_injection(&shared, &shared.provider, target, TurnViewIdentity::IntakeShared).await;
        let current = TurnViewOwner::for_message(target.channel_id, target.message_id, shared.restart.current_generation);
        assert!(reconciler.note_state(
            &shared, target, current, TurnViewIdentity::IntakeShared, TurnViewState::Pending, "late_start",
        ).await);
        assert_eq!(effects.load(Ordering::SeqCst), after_done, "late markers must not follow completion");
    }.with_subscriber(subscriber)).await.expect("local Discord HTTP barrier completed");
    server.abort();
    drop(root);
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

async fn seed_start_attempt(
    reconciler: &TurnViewReconciler,
    shared: &SharedData,
    target: TurnViewTarget,
    owner: &TurnViewOwner,
    source: &'static str,
) -> TurnStartAttempt {
    reconciler
        .note_turn_started_with_attempt(
            shared,
            target,
            owner.clone(),
            TurnViewIdentity::Test("intake-a"),
            source,
        )
        .await
        .attempt()
        .expect(source)
}

#[tokio::test]
async fn regression_4248_start_rollback_to_queued_removes_hourglass_and_cancel_cleans() {
    let _root = scoped_runtime_root();
    let reconciler = TurnViewReconciler::default();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_141, 100_000_000_000_142);
    clear_persisted(target);
    let owner = owner(37, "rollback");

    let start_attempt =
        seed_start_attempt(&reconciler, &shared, target, &owner, "test_seed_pending").await;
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

    let attempt1 =
        seed_start_attempt(&reconciler, &shared, target, &owner, "test_seed_attempt1").await;
    assert_eq!(
        snapshot_reactions(&reconciler, target),
        vec![expected('⏳', "intake-a")]
    );
    let ops_after_attempt1 = reconciler.ops().len();

    let attempt2 = seed_start_attempt(
        &reconciler,
        &shared,
        target,
        &owner,
        "test_redispatch_attempt2",
    )
    .await;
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

    let attempt =
        seed_start_attempt(&reconciler, &shared, target, &owner, "test_seed_pending").await;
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

    let attempt1 =
        seed_start_attempt(&reconciler, &shared, target, &owner, "test_seed_attempt1").await;
    let attempt2 = seed_start_attempt(
        &reconciler,
        &shared,
        target,
        &owner,
        "test_redispatch_attempt2",
    )
    .await;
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

    let attempt1 =
        seed_start_attempt(&reconciler, &shared, target, &owner, "test_seed_attempt1").await;
    let attempt2 = seed_start_attempt(
        &reconciler,
        &shared,
        target,
        &owner,
        "test_redispatch_attempt2",
    )
    .await;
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
    assert_eq!(
        read_persisted(target).version,
        LIVE_QUEUED_MARKER_STATE_VERSION
    );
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
    for (index, generic) in [(0_u64, false), (2, true)] {
        let target = target_with(100_000_000_000_167 + index, 100_000_000_000_168 + index);
        clear_persisted(target);
        let record = persisted_queue_record(
            &shared,
            target,
            shared.provider.as_str(),
            "queued",
            "intake-a",
        );
        write_persisted(&record, target);

        let reconciler = TurnViewReconciler::default();
        if generic {
            reconciler
                .note_turn_cleared(
                    &shared,
                    target,
                    owner(91, "persisted"),
                    TurnViewIdentity::Test("ignored-current-identity"),
                    "test_v1_queue_generic_clear",
                )
                .await;
        } else {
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
        }
        assert_eq!(
            reconciler.ops(),
            vec![TestReactionOp {
                target,
                emoji: '📬',
                add: false,
                identity: "intake-a".to_string(),
            }],
            "clear must remove the legacy marker once with its persisted identity (generic={generic})"
        );
        assert!(!persisted_exists(target));
    }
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

    let start_attempt =
        seed_start_attempt(&reconciler, &shared, target, &owner, "test_seed_pending").await;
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
async fn sequence_start_fail_or_stop_leaves_only_its_terminal_reaction() {
    let _root = scoped_runtime_root();
    for (terminal, emoji) in [(TurnViewState::Failed, '⚠'), (TurnViewState::Stopped, '🛑')] {
        let reconciler = note_sequence(&[TurnViewState::Pending, terminal]).await;
        assert_eq!(
            snapshot_reactions(&reconciler, target()),
            vec![expected(emoji, "intake-a")]
        );
    }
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
    let thread = ChannelId::new(100_000_000_000_202);
    let target = TurnViewTarget::intake_user_message(thread, MessageId::new(100_000_000_000_203));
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
    use TurnViewState::{Completed, None, Pending};
    let _root = scoped_runtime_root();
    for states in [&[Pending, Completed][..], &[Pending, None, Completed]] {
        let reconciler = note_sequence(states).await;
        assert_eq!(
            snapshot_reactions(&reconciler, target()),
            vec![expected('✅', "intake-a")],
            "terminal residues after {states:?}"
        );
    }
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
async fn thread_parent_retry_transient_keeps_persisted_pending_and_retries() {
    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_000_621, 100_000_000_000_622);
    clear_persisted(target);
    let owner = owner(33, "thread-parent-transient");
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
    for (index, provider, applied) in [
        (0_u64, "codex", "pending"),
        (10, shared.provider.as_str(), "mystery"),
    ] {
        let target = target_with(100_000_000_000_701 + index, 100_000_000_000_702 + index);
        clear_persisted(target);
        let record = persisted_record(&shared, target, provider, applied);
        write_persisted(&record, target);

        let reconciler = TurnViewReconciler::default();
        assert!(
            reconciler
                .load_persisted_target(target, &shared, "test")
                .is_none(),
            "{provider}/{applied}"
        );
        assert!(!persisted_exists(target));
        assert!(!reconciler.targets.contains_key(&target));
    }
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

fn observe_injection(
    shared: &Arc<SharedData>,
    target: TurnViewTarget,
) -> (LiveSupervisor, TestConfirmation) {
    let channel = target.channel_id.get();
    let confirmation = TestConfirmation::new(channel);
    let supervisor = LiveSupervisor::new(shared.clone(), shared.provider.clone(), channel);
    assert!(supervisor::observes(&shared.provider, channel));
    (supervisor, confirmation)
}

async fn confirm_queued_injection(shared: &SharedData, target: TurnViewTarget, label: &str) {
    let reconciler = &shared.turn_view_reconciler;
    assert!(
        reconciler
            .note_queue_marker_added(
                shared,
                target,
                owner(7832, label),
                TurnViewIdentity::Test("injected"),
                queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
                "reg_7832_queue",
            )
            .await
    );
    reconciler
        .note_confirmed_injection(
            shared,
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
}

async fn finish_observed_injection(shared: &Arc<SharedData>, target: TurnViewTarget, error: &str) {
    let reconciler = &shared.turn_view_reconciler;
    reconciler.clear_busy_injected(
        shared.clone(),
        target.channel_id,
        Some(('✅', true, "busy_inject_idle")),
    );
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
    .expect(error);
}

#[tokio::test]
async fn reg_7832_observed_busy_injection_keeps_plus_through_idle() {
    let root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let target = target_with(100_000_000_078_320, 100_000_000_078_321);
    let observation = observe_injection(&shared, target);
    confirm_queued_injection(&shared, target, "observed-injection").await;
    let reconciler = &shared.turn_view_reconciler;
    assert_eq!(reconciler.pending_injected_count(target.channel_id), 1);

    finish_observed_injection(&shared, target, "the observed idle completion must run").await;
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![expected('➕', "injected"), expected('✅', "injected")]
    );
    assert!(
        reconciler.ops().iter().all(|op| op.add || op.emoji != '➕'),
        "idle must preserve the absorption receipt"
    );
    drop(observation);
    drop(shared);
    drop(root);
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
    confirm_queued_injection(&shared, target, "unobserved-injection").await;
    let reconciler = &shared.turn_view_reconciler;
    assert_eq!(reconciler.pending_injected_count(target.channel_id), 0);
    reconciler.clear_busy_injected(
        shared.clone(),
        target.channel_id,
        Some(('✅', true, "busy_inject_idle")),
    );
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
    super::super::queue_marker::start_and_drain_kickoff_markers(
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
    let _root = scoped_runtime_root();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::Failed]);
    let target = target_with(100_000_000_078_380, 100_000_000_078_381);
    seed_queued_cleanup_target(&shared, target);
    let observation = observe_injection(&shared, target);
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

    finish_observed_injection(
        &shared,
        target,
        "the retried receipt must remain eligible for idle completion",
    )
    .await;
    assert_eq!(
        snapshot_reactions(reconciler, target),
        vec![
            expected('➕', target.kind.identity_label()),
            expected('✅', target.kind.identity_label())
        ]
    );
    drop(observation);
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
    super::super::queue_marker::start_and_drain_kickoff_markers(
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
    let _root = scoped_runtime_root();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![
            TurnViewDelivery::Failed,
            TurnViewDelivery::Failed,
        ]);
    let target = target_with(100_000_000_078_400, 100_000_000_078_401);
    let observation = observe_injection(&shared, target);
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
    drop(observation);
}

#[tokio::test]
async fn reg_7832_permanent_cleanup_failure_is_not_retried_or_registered() {
    let _root = scoped_runtime_root();
    let mut shared = crate::services::discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().turn_view_reconciler =
        TurnViewReconciler::with_test_deliveries(vec![TurnViewDelivery::FailedPermanent]);
    let target = target_with(100_000_000_078_410, 100_000_000_078_411);
    seed_queued_cleanup_target(&shared, target);
    let observation = observe_injection(&shared, target);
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
    drop(observation);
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
        reg_7832_seed_reactions(&reconciler, target, "injected", &['➕', '📬', '📥', '⏳']);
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

#[tokio::test]
async fn recovered_input_starts_while_stale_reaction_delete_is_in_flight() {
    use axum::http::{Method, StatusCode};
    use tokio::sync::Notify;

    let _root = scoped_runtime_root();
    let shared = crate::services::discord::make_shared_data_for_tests();
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let writes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let router = axum::Router::new().fallback({
        let (entered, release, writes) = (entered.clone(), release.clone(), writes.clone());
        move |method: Method| {
            let (entered, release, writes) = (entered.clone(), release.clone(), writes.clone());
            async move {
                if method == Method::DELETE {
                    entered.notify_one();
                    release.notified().await;
                }
                writes.lock().unwrap().push(method);
                StatusCode::NO_CONTENT
            }
        }
    });
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", socket.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
    let http = Arc::new(
        serenity::HttpBuilder::new("test-token")
            .proxy(proxy)
            .ratelimiter_disabled(true)
            .build(),
    );
    let view = &shared.turn_view_reconciler;
    view.use_test_reaction_http(http.clone());
    let target = target_with(100_000_000_010_181, 100_000_000_010_182);
    let mut msg = serenity::Message::default();
    msg.channel_id = target.channel_id;
    msg.id = target.message_id;
    msg.reactions = serde_json::from_value(serde_json::json!([{
        "count": 1, "count_details": {"normal": 1, "burst": 0}, "me": true, "me_burst": false,
        "emoji": {"id": null, "name": "⏳"}, "burst_colors": []
    }]))
    .unwrap();
    let mut cleanup = tokio::spawn(recovered_reaction_cleanup(&shared, &http, &msg).unwrap());
    tokio::select! {
        () = entered.notified() => {},
        result = &mut cleanup => panic!("cleanup ended before DELETE reached the server: {result:?}"),
    }
    assert!(view.target_lock(target).try_lock().is_ok());
    let start = note_intake_turn_started_current_with_attempt(
        &shared,
        &http,
        target.channel_id,
        target.message_id,
        "test_recovery_start",
    )
    .await;
    assert!(start.delivered() && start.attempt().is_some());
    assert_eq!(*writes.lock().unwrap(), [Method::PUT]);
    assert!(!cleanup.is_finished());
    release.notify_one();
    cleanup.await.unwrap();
    assert_eq!(
        *writes.lock().unwrap(),
        [Method::PUT, Method::DELETE, Method::PUT]
    );
    recovered_reaction_cleanup(&shared, &http, &msg)
        .unwrap()
        .await;
    assert_eq!(writes.lock().unwrap().len(), 3);
    server.abort();
}

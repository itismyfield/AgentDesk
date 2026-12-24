use super::{
    ChannelId, InflightTurnState, MessageId, ProviderKind, complete_status_panel_v2,
    status_panel_completion_edit_aliases_newer_turn,
};
use crate::services::discord::formatting::ReplaceLongMessageOutcome;
use crate::services::discord::gateway::TurnGateway;
use crate::services::discord::inflight::save_inflight_state;
use crate::services::git::GitCommand;
use std::fs;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
type TestGatewayFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

struct StatusPanelFallbackGateway {
    sent_messages: Arc<Mutex<Vec<String>>>,
    edited_message_ids: Arc<Mutex<Vec<MessageId>>>,
    edit_error: Option<String>,
    edited_bodies: Mutex<Vec<String>>,
    deleted_ids: Mutex<Vec<MessageId>>,
    replacement_ids: Mutex<Vec<MessageId>>,
    send_id: MessageId,
    can_chain_locally: bool,
    child: Option<ChildFixture>,
}

struct ChildFixture {
    entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    release: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    completion: Arc<Mutex<Option<tokio::sync::oneshot::Sender<()>>>>,
    disposed: Option<tokio::sync::oneshot::Sender<()>>,
    path: std::path::PathBuf,
}
impl Drop for ChildFixture {
    fn drop(&mut self) {
        std::fs::write(&self.path, b"child cleanup").unwrap();
        let _ = self.disposed.take().unwrap().send(());
    }
}

impl Default for StatusPanelFallbackGateway {
    fn default() -> Self {
        Self {
            sent_messages: Arc::new(Mutex::new(Vec::new())),
            edited_message_ids: Arc::new(Mutex::new(Vec::new())),
            edit_error: None,
            edited_bodies: Mutex::new(Vec::new()),
            deleted_ids: Mutex::new(Vec::new()),
            replacement_ids: Mutex::new(Vec::new()),
            send_id: MessageId::new(1_500_000_000_000_999),
            can_chain_locally: true,
            child: None,
        }
    }
}

impl TurnGateway for StatusPanelFallbackGateway {
    fn send_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        content: &'a str,
        _: bool,
    ) -> TestGatewayFuture<'a, Result<MessageId, String>> {
        let sent_messages = self.sent_messages.clone();
        let send_id = self.send_id;
        Box::pin(async move {
            sent_messages
                .lock()
                .expect("sent messages lock")
                .push(content.to_string());
            Ok(send_id)
        })
    }

    fn edit_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        message_id: MessageId,
        content: &'a str,
        _: bool,
    ) -> TestGatewayFuture<'a, Result<(), String>> {
        self.edited_bodies.lock().unwrap().push(content.to_string());
        let edited_message_ids = self.edited_message_ids.clone();
        let edit_error = self.edit_error.clone();
        Box::pin(async move {
            edited_message_ids
                .lock()
                .expect("edited ids lock")
                .push(message_id);
            match edit_error {
                Some(error) => Err(error),
                None => Ok(()),
            }
        })
    }

    fn delete_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        id: MessageId,
    ) -> TestGatewayFuture<'a, Result<(), String>> {
        self.deleted_ids.lock().unwrap().push(id);
        Box::pin(async move {
            if let Some(child) = &self.child {
                let release = child.release.lock().unwrap().take().unwrap();
                child
                    .entered
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .send(())
                    .unwrap();
                release.await.unwrap();
            }
            Ok(())
        })
    }

    fn replace_message_with_outcome<'a>(
        &'a self,
        _channel_id: ChannelId,
        message_id: MessageId,
        _content: &'a str,
    ) -> TestGatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        self.replacement_ids.lock().unwrap().push(message_id);
        Box::pin(async { Ok(ReplaceLongMessageOutcome::EditedOriginal) })
    }

    fn schedule_retry_with_history<'a>(
        &'a self,
        _channel_id: ChannelId,
        _user_message_id: MessageId,
        _user_text: &'a str,
    ) -> TestGatewayFuture<'a, ()> {
        Box::pin(async {})
    }

    fn schedule_retry_with_history_with_completion<'a>(
        &'a self,
        _channel_id: ChannelId,
        _user_message_id: MessageId,
        _user_text: &'a str,
        completion_tx: tokio::sync::oneshot::Sender<()>,
    ) -> TestGatewayFuture<'a, ()> {
        Box::pin(async move {
            if let Some(child) = &self.child {
                *child.completion.lock().unwrap() = Some(completion_tx);
                let release = child.release.lock().unwrap().take().unwrap();
                child
                    .entered
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .send(())
                    .unwrap();
                release.await.unwrap();
            } else {
                let _ = completion_tx.send(());
            }
        })
    }

    fn dispatch_queued_turn<'a>(
        &'a self,
        _channel_id: ChannelId,
        _intervention: &'a super::super::Intervention,
        _request_owner_name: &'a str,
        _has_more_queued_turns: bool,
        _dispatch_lease: Option<std::sync::Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> TestGatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn validate_live_routing<'a>(
        &'a self,
        _channel_id: ChannelId,
    ) -> TestGatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn requester_mention(&self) -> Option<String> {
        None
    }

    fn can_chain_locally(&self) -> bool {
        self.can_chain_locally
    }

    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Claude)
    }
}

fn make_status_panel_v2_shared_for_tests() -> Arc<crate::services::discord::SharedData> {
    super::super::make_shared_data_for_tests()
}

fn make_two_message_status_panel_shared_for_tests() -> Arc<crate::services::discord::SharedData> {
    let mut shared = make_status_panel_v2_shared_for_tests();
    Arc::get_mut(&mut shared)
        .expect("fresh test shared data should be uniquely owned")
        .ui
        .two_message_panel_enabled = true;
    shared
}

fn git_available_for_wip_warning() -> bool {
    GitCommand::new().arg("--version").run_output().is_ok()
}

fn init_git_repo_for_wip_warning() -> Option<tempfile::TempDir> {
    if !git_available_for_wip_warning() {
        return None;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    GitCommand::new()
        .repo(temp.path())
        .arg("init")
        .run_output()
        .expect("git init");
    Some(temp)
}

struct RuntimeRootGuard {
    previous: Option<std::ffi::OsString>,
    _root: tempfile::TempDir,
}

impl RuntimeRootGuard {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("runtime root");
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", root.path()) };
        Self {
            previous,
            _root: root,
        }
    }
}

impl Drop for RuntimeRootGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            Some(value) => unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", value) },
            None => unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") },
        }
    }
}

fn isolate_agentdesk_runtime_root() -> (
    crate::config::test_env_lock::SharedTestEnvLockGuard,
    RuntimeRootGuard,
) {
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    (lock, RuntimeRootGuard::new())
}

fn wip_warning_inflight_state(
    provider: &ProviderKind,
    channel_id: u64,
    user_msg_id: u64,
    worktree_path: &Path,
) -> InflightTurnState {
    let mut state: InflightTurnState = serde_json::from_value(serde_json::json!({
        "version": 9,
        "provider": provider.as_str(),
        "channel_id": channel_id,
        "channel_name": "wip-warning-integration-test",
        "request_owner_user_id": 42,
        "user_msg_id": user_msg_id,
        "current_msg_id": user_msg_id + 1,
        "current_msg_len": 0,
        "user_text": "turn",
        "source": "text",
        "session_id": null,
        "tmux_session_name": null,
        "output_path": null,
        "input_fifo_path": null,
        "last_offset": 0,
        "full_response": "",
        "response_sent_offset": 0,
        "started_at": "2026-01-01 00:00:00",
        "updated_at": "2026-01-01 00:00:00"
    }))
    .expect("wip warning inflight state");
    state.worktree_path = Some(worktree_path.display().to_string());
    state
}

// #3161: the bridge-path status-panel turn-aliasing gate. A NEWER follow-up
// turn re-adopted THIS turn's captured panel between turn start and
// completion (the on-disk row now carries a different, real `user_msg_id`
// pointing at the SAME `status_message_id`), so the older bridge turn must
// NOT edit it — that would alias the newer turn's live panel.
#[test]
fn completion_edit_skips_when_newer_turn_owns_this_panel() {
    let panel = MessageId::new(1513026206897000000);

    assert!(
        status_panel_completion_edit_aliases_newer_turn(
            7_000_001,
            Some(panel),
            7_000_999,
            Some(panel.get()),
        ),
        "a different real on-disk turn owning THIS panel must suppress the edit"
    );
}

#[tokio::test]
async fn retired_panel_completion_edits_in_place_and_never_reposts_after_404() {
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let panel = MessageId::new(1_546_054_800_008_706_001);
    for two_messages in [false, true] {
        for (failure, label) in [(false, "✅ 완료"), (true, "⚠️ 실패")] {
            for missing in [false, true] {
                let channel = ChannelId::new(
                    8_706_000
                        + u64::from(two_messages) * 4
                        + u64::from(failure) * 2
                        + u64::from(missing),
                );
                let shared = if two_messages {
                    make_two_message_status_panel_shared_for_tests()
                } else {
                    make_status_panel_v2_shared_for_tests()
                };
                let gateway = StatusPanelFallbackGateway {
                    edit_error: missing.then(|| "404 Unknown Message".to_string()),
                    ..Default::default()
                };
                let mut last = String::new();
                assert!(
                    complete_status_panel_v2(
                        &shared,
                        &gateway,
                        channel,
                        Some(panel),
                        &ProviderKind::Claude,
                        1_700_000_000,
                        &mut last,
                        false,
                        false,
                        "retired_panel",
                        41,
                        true,
                        failure
                    )
                    .await
                );
                assert_eq!(
                    gateway.edited_message_ids.lock().unwrap().as_slice(),
                    &[panel]
                );
                let bodies = gateway.edited_bodies.lock().unwrap();
                assert_eq!(bodies.len(), 1);
                assert!(bodies[0].contains(label), "{}", bodies[0]);
                if missing {
                    assert!(last.is_empty());
                } else {
                    assert_eq!(last, bodies[0]);
                }
                assert!(gateway.sent_messages.lock().unwrap().is_empty());
                assert!(gateway.replacement_ids.lock().unwrap().is_empty());
            }
        }
    }
}

#[test]
fn background_refreshes_keep_delivered_wip_warning_through_final_refresh_5350() {
    // No git skip: a missing git must fail instead of passing without a warning.
    let worktree = init_git_repo_for_wip_warning().expect("git is required for this test");
    fs::write(worktree.path().join("untracked.txt"), "untracked\n").expect("write untracked file");
    let (_env_lock, _runtime_root) = isolate_agentdesk_runtime_root();
    // A sync owner keeps the env lock outside the async body (clippy::await_holding_lock).
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime")
        .block_on(refresh_sequence_keeps_wip_warning(worktree.path()));
}

async fn refresh_sequence_keeps_wip_warning(worktree: &Path) {
    use crate::services::agent_protocol::StatusEvent;
    use crate::services::discord::footer_view_reconciler as fvr;

    let shared = make_status_panel_v2_shared_for_tests();
    let events = &shared.ui.placeholder_live_events;
    let sink = fvr::FooterViewTestSink::default();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(5_350_201);
    let message_id = MessageId::new(5_350_203);
    let owner = fvr::CompletionFooterOwner::new(5_350_202, 1_700_000_000);
    fvr::completion_footer_forget_registered_target(channel_id);
    save_inflight_state(&wip_warning_inflight_state(
        &provider,
        channel_id.get(),
        owner.user_msg_id,
        worktree,
    ))
    .expect("save inflight state");
    for id in ["5350-a", "5350-b"] {
        events.push_status_event(
            channel_id,
            StatusEvent::BackgroundTaskStart {
                name: "Bash".into(),
                summary: format!("job {id}"),
                tool_use_id: id.into(),
            },
        );
    }
    let end = |id: &str| {
        events.push_status_event(
            channel_id,
            StatusEvent::BackgroundTaskEnd {
                tool_use_id: id.into(),
                success: true,
            },
        );
    };
    let assert_step = |step: usize, registered: bool| {
        let edits = sink.edits();
        assert_eq!(edits.len(), step, "step {step} must take the edit path");
        let wire = &edits[step - 1].text;
        assert_eq!(edits[step - 1].message_id, message_id);
        assert_eq!(wire.matches("커밋되지 않은 변경사항").count(), 1, "{wire}");
        assert_eq!(wire.matches("⏱").count(), 1, "{wire}");
        assert!(
            crate::services::discord::formatting::discord_message_units(wire)
                <= crate::domain::message_split::DISCORD_MSG_LIMIT
        );
        assert!(crate::services::discord::http::discord_content_or_zwsp(wire).is_ok());
        assert_eq!(
            fvr::completion_footer_registered_failure_count(channel_id).is_some(),
            registered
        );
        wire.clone()
    };

    assert!(
        fvr::note_turn_completed_footer(
            fvr::FooterViewWriter::test(shared.as_ref(), &sink),
            channel_id,
            Some(message_id),
            owner,
            &provider,
            "Final answer",
            "⠸",
            false,
            false,
            "5350_completion",
        )
        .await
    );
    assert!(assert_step(1, true).contains("job 5350-a ⠸"));

    end("5350-a");
    let refresh = || {
        fvr::note_background_refresh_due(
            fvr::FooterViewWriter::test(shared.as_ref(), &sink),
            channel_id,
            Some(owner),
            "⠼",
            "5350_refresh",
        )
    };
    assert!(refresh().await);
    let wire = assert_step(2, true);
    assert!(wire.contains("job 5350-a ✓") && wire.contains("job 5350-b ⠼"));

    // The card claims b's terminal slot, so the last refresh renders no block.
    end("5350-b");
    assert!(events.claim_terminal_slot_for_card(channel_id, "background", Some("5350-b")));
    let rendered = events.render_completion_footer(channel_id, &provider, "⠼");
    assert!(rendered.block.is_none() && !rendered.has_unfinished_entries);
    assert!(refresh().await);
    let wire = assert_step(3, false);
    assert!(wire.contains("Final answer") && !wire.contains("job 5350"));
}

// #4891: the ledger and the Discord surface are two independent outcomes. A
// durable-singleton commit failure must NOT be reported as a completion
// failure: the watcher tail reads that `false` as "recover this panel" and
// hands it to `status_panel_orphan_store::drain()`, which `delete_message`s it.
//
// The inflight row here has already moved on to the NEXT turn's panel and no
// durable singleton was ever written, so `commit_if_owned_or_current` genuinely
// fails. Completion must still report success, edit the panel into its
// completion footer, and leave nothing queued for deletion.
#[tokio::test]
async fn confirmed_tui_footer_refresh_leaves_existing_body_alone() {
    use crate::services::agent_protocol::{RuntimeHandoffKind, StatusEvent};
    use crate::services::discord::footer_view_reconciler as fvr;
    let _root = crate::config::TestRuntimeRootGuard::new();

    for (case, provider, runtime, body, replace, expected) in [
        (
            1,
            ProviderKind::Claude,
            RuntimeHandoffKind::ClaudeTui,
            "Old answer",
            false,
            0,
        ),
        (
            2,
            ProviderKind::Codex,
            RuntimeHandoffKind::CodexTui,
            "Old answer",
            true,
            0,
        ),
        (
            3,
            ProviderKind::Codex,
            RuntimeHandoffKind::CodexTui,
            "",
            false,
            1,
        ),
        (
            4,
            ProviderKind::Claude,
            RuntimeHandoffKind::ProcessBackend,
            "Old answer",
            true,
            1,
        ),
    ] {
        let channel = ChannelId::new(5_350_400 + case);
        let message = MessageId::new(5_350_500 + case);
        let owner =
            fvr::CompletionFooterOwner::new(5_350_600 + case, chrono::Utc::now().timestamp());
        let mut state = InflightTurnState::new(
            provider.clone(),
            channel.get(),
            None,
            1,
            owner.user_msg_id,
            message.get(),
            "input".into(),
            None,
            None,
            None,
            None,
            0,
        );
        state.runtime_kind = Some(runtime);
        crate::services::discord::inflight::save_inflight_state(&state).unwrap();
        let shared = make_status_panel_v2_shared_for_tests();
        shared.ui.placeholder_live_events.push_status_event(
            channel,
            StatusEvent::BackgroundTaskStart {
                name: "Bash".into(),
                summary: "work".into(),
                tool_use_id: "job".into(),
            },
        );
        let sink = fvr::FooterViewTestSink::default();
        let writer = fvr::FooterViewWriter::test(shared.as_ref(), &sink);
        assert!(
            fvr::note_turn_completed_footer(
                writer,
                channel,
                Some(message),
                owner,
                &provider,
                body,
                "⠋",
                false,
                false,
                "test",
            )
            .await
        );
        assert_eq!(sink.edits().len(), 1, "initial edit for case {case}");

        let refreshed =
            fvr::note_background_refresh_due(writer, channel, Some(owner), "⠼", "test").await;
        assert_eq!(
            sink.edits().len() - 1,
            expected,
            "refresh PATCH count for case {case}"
        );
        assert_eq!(refreshed, expected != 0);
        let before = sink.edits().len();
        if replace {
            let successor = MessageId::new(message.get() + 100);
            let successor_owner =
                fvr::CompletionFooterOwner::new(owner.user_msg_id + 100, owner.started_at_unix);
            assert!(
                fvr::note_turn_completed_footer(
                    writer,
                    channel,
                    Some(successor),
                    successor_owner,
                    &ProviderKind::Antigravity,
                    "New answer",
                    "⠋",
                    false,
                    false,
                    "test",
                )
                .await
            );
            assert_eq!(
                sink.edits()[before..]
                    .iter()
                    .filter(|edit| edit.message_id == successor)
                    .count(),
                1
            );
            let _ = fvr::note_footer_superseded(writer, channel, successor_owner, "test").await;
        } else {
            let superseded = fvr::note_footer_superseded(writer, channel, owner, "test").await;
            assert_eq!(superseded, expected != 0);
        }
        let edits = sink.edits();
        let old_edits: Vec<_> = edits[1..]
            .iter()
            .filter(|edit| edit.message_id == message)
            .collect();
        assert_eq!(
            old_edits.len(),
            expected * 2,
            "refresh and supersede PATCH count for case {case}"
        );
        assert!(old_edits.iter().all(|edit| edit.text.starts_with(body)));
    }
}

#[tokio::test]
async fn ledger_commit_failure_does_not_delete_a_completed_panel_4891() {
    let (_env_lock, _runtime_root) = isolate_agentdesk_runtime_root();
    let shared = make_two_message_status_panel_shared_for_tests();
    let gateway = StatusPanelFallbackGateway::default();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_891_101);
    let user_msg_id = 4_891_102;
    let panel = MessageId::new(1_546_054_800_000_000_000);
    let next_turn_panel = MessageId::new(1_549_073_333_334_000_000);

    // The NEXT turn already re-bound the on-disk row onto its own panel, and the
    // durable singleton was never written for either id → the ledger commit for
    // the completing panel fails ("status panel singleton ownership changed").
    save_inflight_state(&inflight_row_owned_by(
        &provider,
        channel_id.get(),
        user_msg_id + 500,
        next_turn_panel.get(),
    ))
    .expect("persist the next turn's row");
    use crate::services::discord::status_panel_orphan_store as orphans;
    orphans::tests::enqueue_pending_bind(
        &provider,
        &shared.token_hash,
        channel_id.get(),
        panel.get(),
        None,
    );

    let mut last_status_panel_text = String::new();
    let committed = complete_status_panel_v2(
        shared.as_ref(),
        &gateway,
        channel_id,
        Some(panel),
        &provider,
        1_700_000_000,
        &mut last_status_panel_text,
        false,
        false,
        "test_4891_ledger_failure_is_not_completion_failure",
        user_msg_id,
        true,
        false,
    )
    .await;

    assert!(gateway.edited_bodies.lock().unwrap()[0].contains("완료"));
    assert!(gateway.deleted_ids.lock().unwrap().is_empty());
    let ledger = crate::services::discord::status_panel_singleton_store::load;
    assert_eq!(
        ledger(&provider, &shared.token_hash, channel_id.get()),
        None,
        "precondition: the durable singleton commit really did fail"
    );
    assert!(
        committed,
        "a ledger-only failure must not be reported as a completion failure"
    );
    let edited = gateway.edited_message_ids.lock().expect("edited ids lock");
    assert_eq!(
        edited.as_slice(),
        &[panel],
        "the completed panel must stay in the channel as an EDIT, never a re-send"
    );
    let sent = gateway.sent_messages.lock().expect("sent messages lock");
    assert!(
        sent.is_empty(),
        "a ledger failure must not mint a replacement panel"
    );
    assert!(
        last_status_panel_text.contains("완료"),
        "the panel must be left in its completion-footer state"
    );
    assert!(
        orphans::load_pending(&provider, &shared.token_hash).is_empty(),
        "a completed panel must not be left queued for orphan deletion"
    );
    assert!(
        !orphans::is_queued(&provider, &shared.token_hash, channel_id.get(), panel.get()),
        "the orphan drain must find nothing to delete for the completed panel"
    );
}

fn inflight_row_owned_by(
    provider: &ProviderKind,
    channel_id: u64,
    user_msg_id: u64,
    status_panel_msg_id: u64,
) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        provider.clone(),
        channel_id,
        Some("alias-epilogue-test".to_string()),
        42,
        user_msg_id,
        user_msg_id + 1,
        "turn".to_string(),
        None,
        None,
        None,
        None,
        0,
    );
    state.status_message_id = Some(status_panel_msg_id);
    state
}

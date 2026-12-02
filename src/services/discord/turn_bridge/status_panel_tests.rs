use super::super::complete_bridge_terminal_footer_or_status_panel_with_sniffer;
use super::{
    ChannelId, InflightTurnState, MessageId, ProviderKind, StatusPanelCompletionAction,
    bridge_epilogue_identity_guards_inflight_clear, complete_status_panel_v2,
    migrate_separate_status_panel_to_footer, status_panel_completion_action,
    status_panel_completion_edit_aliases_newer_turn,
    status_panel_completion_ready_after_terminal_body, status_panel_message_id_for_turn,
    status_panel_message_missing_error, status_panel_wip_inflight_for_completion,
};
use crate::services::discord::formatting::ReplaceLongMessageOutcome;
use crate::services::discord::gateway::TurnGateway;
use crate::services::discord::inflight::{
    GuardedClearOutcome, InflightTurnIdentity, clear_inflight_state,
    clear_inflight_state_if_matches, clear_inflight_state_if_matches_zero_owned,
    load_inflight_state, save_inflight_state,
};
use crate::services::git::GitCommand;
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::ActiveTurnKind;
use serenity::all::UserId;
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
        _message_id: MessageId,
        _content: &'a str,
    ) -> TestGatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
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

fn test_inflight_state() -> InflightTurnState {
    serde_json::from_value(serde_json::json!({
        "version": 9,
        "provider": "codex",
        "channel_id": 1,
        "channel_name": "adk-cdx-test",
        "request_owner_user_id": 2,
        "user_msg_id": 3,
        "current_msg_id": 4,
        "current_msg_len": 0,
        "user_text": "test turn",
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
    .expect("test inflight state")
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

#[test]
fn fresh_turn_discards_stale_status_panel_message_id() {
    let mut state = test_inflight_state();
    state.status_message_id = Some(99);

    let status_panel_msg_id = status_panel_message_id_for_turn(&mut state, false);

    assert_eq!(status_panel_msg_id, None);
    assert_eq!(state.status_message_id, None);
}

// #3560 codex review: default-OFF → default-ON migration guard. A turn that
// created a real separate status panel under default-OFF must have that panel
// finalized (edited to a migration notice) when it resumes under footer mode,
// instead of orphaning the Discord message.
#[tokio::test]
async fn footer_migration_edits_and_clears_existing_separate_panel() {
    let gateway = StatusPanelFallbackGateway::default();
    let mut state = test_inflight_state();
    state.status_message_id = Some(9_876_543_210);

    let migrated =
        migrate_separate_status_panel_to_footer(&gateway, ChannelId::new(4321), &mut state).await;

    assert!(
        migrated,
        "an existing separate panel should report a migration"
    );
    assert_eq!(
        state.status_message_id, None,
        "handle must be cleared after migration"
    );
    let edited = gateway.edited_message_ids.lock().expect("edited ids lock");
    assert_eq!(
        edited.as_slice(),
        &[MessageId::new(9_876_543_210)],
        "the old separate panel must be edited exactly once"
    );
}

#[test]
fn completion_action_does_not_fallback_when_panel_text_already_committed() {
    let panel_text = "응답 완료";

    let action = status_panel_completion_action(None, panel_text, panel_text);

    assert_eq!(action, StatusPanelCompletionAction::AlreadyCommitted);
}

// #3161: the bridge-path status-panel turn-aliasing gate. A NEWER follow-up
// turn re-adopted THIS turn's captured panel between turn start and
// completion (the on-disk row now carries a different, real `user_msg_id`
// pointing at the SAME `status_message_id`), so the older bridge turn must
// NOT edit it — that would alias the newer turn's live panel.
#[test]
fn completion_edit_skips_when_newer_turn_owns_this_panel() {
    let panel = MessageId::new(1510319194921504931);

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
async fn multiple_completion_paths_render_wip_warning_exactly_once() {
    let Some(worktree) = init_git_repo_for_wip_warning() else {
        return;
    };
    fs::write(worktree.path().join("untracked.txt"), "untracked\n").expect("write untracked file");
    let (_env_lock, _runtime_root) = isolate_agentdesk_runtime_root();
    let shared = make_status_panel_v2_shared_for_tests();
    let gateway = StatusPanelFallbackGateway::default();
    let footer_sink =
        crate::services::discord::footer_view_reconciler::FooterViewTestSink::default();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(3_792_030);
    let user_msg_id = 3_792_031;
    save_inflight_state(&wip_warning_inflight_state(
        &provider,
        channel_id.get(),
        user_msg_id,
        worktree.path(),
    ))
    .expect("save inflight state");

    assert!(
        crate::services::discord::footer_view_reconciler::note_turn_completed_footer(
            crate::services::discord::footer_view_reconciler::FooterViewWriter::test(
                shared.as_ref(),
                &footer_sink,
            ),
            channel_id,
            Some(MessageId::new(3_792_032)),
            crate::services::discord::footer_view_reconciler::CompletionFooterOwner::new(
                user_msg_id,
                1_700_000_000,
            ),
            &provider,
            "Final answer",
            "⠸",
            false,
            false,
            "test_footer_completion_path",
        )
        .await
    );

    let mut last_status_panel_text = String::new();
    assert!(
        complete_status_panel_v2(
            shared.as_ref(),
            &gateway,
            channel_id,
            Some(MessageId::new(3_792_033)),
            &provider,
            1_700_000_000,
            &mut last_status_panel_text,
            false,
            false,
            "test_status_panel_completion_path",
            user_msg_id,
            true,
            false,
        )
        .await
    );

    let footer_edits = footer_sink.edits();
    let status_messages = gateway.edited_bodies.lock().unwrap().clone();
    assert!(gateway.sent_messages.lock().unwrap().is_empty());
    assert_eq!(footer_edits.len(), 1);
    assert_eq!(status_messages.len(), 1);
    assert!(footer_edits[0].text.contains("Final answer"));
    let warning_count = footer_edits
        .iter()
        .map(|edit| edit.text.matches("커밋되지 않은 변경사항").count())
        .sum::<usize>()
        + status_messages
            .iter()
            .map(|message| message.matches("커밋되지 않은 변경사항").count())
            .sum::<usize>();
    assert_eq!(
        warning_count, 1,
        "footer reconciler and status-panel completion must share one inflight-key dedup"
    );
    crate::services::discord::footer_view_reconciler::completion_footer_forget_registered_target(
        channel_id,
    );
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
            fvr::completion_footer_has_registered_target(channel_id),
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
// The 2026-07-24 operator repro lost two live panels this way
// (`panel_message_id=1530266420234031306` / `…449355210913`).
//
// The inflight row here has already moved on to the NEXT turn's panel and no
// durable singleton was ever written, so `commit_if_owned_or_current` genuinely
// fails. Completion must still report success, edit the panel into its
// completion footer, and leave nothing queued for deletion.
#[tokio::test]
async fn ledger_commit_failure_does_not_delete_a_completed_panel_4891() {
    let (_env_lock, _runtime_root) = isolate_agentdesk_runtime_root();
    let shared = make_two_message_status_panel_shared_for_tests();
    let gateway = StatusPanelFallbackGateway::default();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_891_101);
    let user_msg_id = 4_891_102;
    let panel = MessageId::new(1_530_266_420_234_031_306);
    let next_turn_panel = MessageId::new(1_530_266_449_355_210_913);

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
    orphans::enqueue_pending_bind(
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

// #4860 (a): the singleton status panel is a state DISPLAY, not a log — the
// background-waiting completion and the final completion must both land as
// EDITS of the SAME panel message (never a new send), and the durable
// singleton binding must keep pointing at that one message throughout.
#[tokio::test]
async fn singleton_panel_state_transitions_edit_the_same_message() {
    let (_env_lock, _runtime_root) = isolate_agentdesk_runtime_root();
    let shared = make_two_message_status_panel_shared_for_tests();
    let gateway = StatusPanelFallbackGateway::default();
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(4_860_101);
    let panel = MessageId::new(1_500_000_000_486_010);
    let mut owner = InflightTurnState::new(
        provider.clone(),
        channel_id.get(),
        Some("singleton-completion-test".to_string()),
        42,
        4_860_102,
        4_860_103,
        "turn".to_string(),
        None,
        None,
        None,
        None,
        0,
    );
    owner.status_message_id = Some(panel.get());
    owner.status_panel_generation = 7;
    save_inflight_state(&owner).expect("persist singleton completion owner");
    crate::services::discord::status_panel_singleton_store::bind_if_owned(
        &provider,
        &shared.token_hash,
        channel_id.get(),
        panel.get(),
        None,
    )
    .expect("seed singleton completion binding");
    let mut last_status_panel_text = String::new();

    // Transition 1: turn ended, background agents still pending → panel edit.
    let committed = complete_status_panel_v2(
        shared.as_ref(),
        &gateway,
        channel_id,
        Some(panel),
        &provider,
        1_700_000_000,
        &mut last_status_panel_text,
        false,
        true,
        "test_singleton_transition_pending",
        4_860_102,
        true,
        false,
    )
    .await;
    assert!(committed);

    // The panel content changes (fresh context usage arrived) …
    assert!(
        shared
            .ui
            .placeholder_live_events
            .set_context_panel_usage(channel_id, None, 460_000, 0, 0, 1_000_000, 50)
    );

    // Transition 2: fully completed → the SAME message is edited again.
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
        "test_singleton_transition_final",
        4_860_102,
        true,
        false,
    )
    .await;
    assert!(committed);

    assert_eq!(
        gateway
            .edited_message_ids
            .lock()
            .expect("edited ids lock")
            .as_slice(),
        &[panel, panel],
        "both completion states must EDIT the one singleton panel message"
    );
    assert!(
        gateway
            .sent_messages
            .lock()
            .expect("sent messages lock")
            .is_empty(),
        "state transitions must never mint a new panel message"
    );
    assert_eq!(
        crate::services::discord::status_panel_singleton_store::load(
            &provider,
            &shared.token_hash,
            channel_id.get(),
        )
        .map(|binding| binding.panel_message_id),
        Some(panel.get()),
        "the durable singleton binding must survive every transition on the same id"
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

// #3161 (codex P1): the production skip-branch -> epilogue-cleanup
// interaction. An OLD bridge turn whose status-panel completion EDIT is
// correctly alias-skipped (a NEWER turn re-adopted its panel between turn
// start and completion) MUST NOT remove the NEWER owner's on-disk inflight
// row in its epilogue. Before the identity guard the removal at the
// `clear_inflight_state` site was unconditional, so the OLD turn deleted the
// NEWER owner's row -> the newer turn's status panel was left permanently
// non-complete.
//
// RED->GREEN: this test drives the REAL on-disk inflight layer and the REAL
// production decision seam (`bridge_epilogue_identity_guards_inflight_clear`
// + `clear_inflight_state_if_matches`). Without the guard the epilogue would
// run the unconditional `clear_inflight_state` (asserted as the regression
// vector below) and the newer owner's row would be gone -> the final
// `load_inflight_state` assertion fails.
#[test]
fn alias_skipped_old_turn_does_not_remove_newer_owners_inflight_row() {
    let _lock = crate::services::turn_orchestrator::test_support::lock_test_env();
    let tmp = tempfile::tempdir().unwrap();
    struct EnvGuard;
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            unsafe { std::env::remove_var("AGENTDESK_ROOT_DIR") };
        }
    }
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", tmp.path().to_str().unwrap()) };
    let _env_guard = EnvGuard;

    let provider = ProviderKind::Claude;
    let channel_id = 3_161_900u64;
    let panel = MessageId::new(1_510_319_194_921_504_931);
    let old_turn_user_msg_id = 7_000_001u64;
    let newer_turn_user_msg_id = 7_000_999u64;

    // A NEWER follow-up turn now owns the on-disk row AND has re-adopted the
    // SAME status panel the OLD turn captured at its start.
    save_inflight_state(&inflight_row_owned_by(
        &provider,
        channel_id,
        newer_turn_user_msg_id,
        panel.get(),
    ))
    .unwrap();

    // Production step 1: the OLD turn re-reads the current on-disk row at
    // completion and decides whether to EDIT the panel. The newer owner of
    // THIS panel must alias-skip the edit.
    let on_disk = load_inflight_state(&provider, channel_id).expect("newer row on disk");
    assert!(
        status_panel_completion_edit_aliases_newer_turn(
            old_turn_user_msg_id,
            Some(panel),
            on_disk.user_msg_id,
            on_disk.status_message_id,
        ),
        "precondition: the OLD turn's panel edit must be alias-skipped"
    );

    // Sanity / regression-vector: the OLD pre-fix behavior (unconditional
    // clear) WOULD have removed the newer owner's row. We assert the guard
    // routes AWAY from that path for a real this-turn identity.
    assert!(
        bridge_epilogue_identity_guards_inflight_clear(old_turn_user_msg_id),
        "a real (non-zero) this-turn identity must be identity-guarded in the epilogue"
    );

    // Production step 2: the OLD turn's epilogue cleanup. This mirrors the
    // exact production fork at the `clear_inflight_state` site.
    if bridge_epilogue_identity_guards_inflight_clear(old_turn_user_msg_id) {
        let outcome = clear_inflight_state_if_matches(&provider, channel_id, old_turn_user_msg_id);
        assert_eq!(
            outcome,
            GuardedClearOutcome::UserMsgMismatch,
            "the OLD turn must NOT clear a row that now belongs to the newer turn"
        );
    } else {
        clear_inflight_state(&provider, channel_id);
    }

    // The newer owner's row must survive the OLD turn's epilogue. (Pre-fix
    // unconditional clear deleted it here -> RED.)
    let survived = load_inflight_state(&provider, channel_id)
        .expect("newer owner's inflight row must survive the OLD turn's epilogue");
    assert_eq!(
        survived.user_msg_id, newer_turn_user_msg_id,
        "the surviving row must still belong to the newer turn"
    );

    // And the NEWER turn can still complete normally: its own epilogue (same
    // turn owns the row) clears it.
    let cleared = clear_inflight_state_if_matches(&provider, channel_id, newer_turn_user_msg_id);
    assert_eq!(
        cleared,
        GuardedClearOutcome::Cleared,
        "the newer turn must still be able to clear its own row at completion"
    );
    assert!(
        load_inflight_state(&provider, channel_id).is_none(),
        "the row is gone once the newer (owning) turn completes"
    );
}

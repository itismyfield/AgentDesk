use std::sync::Arc;
use std::time::Duration;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::SharedData;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::live_bridge::{
    START_WAIT, is_live, register_or_requeue, register_original, retain_original, slot,
    try_recovery, with_fresh_guard_config,
};
use crate::services::provider::{CancelToken, ProviderKind};

#[tokio::test]
async fn same_slot_originals_overlap_and_both_exclude_recovery() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Codex;
    let first = Arc::new(CancelToken::new());
    let second = Arc::new(CancelToken::new());
    let one = register_original(&provider, 655_201_001, &first)
        .await
        .unwrap();
    let two = register_original(&provider, 655_201_001, &second)
        .await
        .unwrap();
    assert!(try_recovery(&provider, 655_201_001).is_err());
    drop(one);
    assert!(try_recovery(&provider, 655_201_001).is_err());
    drop(two);
    assert!(try_recovery(&provider, 655_201_001).is_ok());
}

#[tokio::test(start_paused = true)]
async fn recovery_first_bounds_original_start_without_provider_execution() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Codex;
    let recovery = try_recovery(&provider, 655_201_002).unwrap();
    let token = Arc::new(CancelToken::new());
    let start = tokio::time::Instant::now();
    assert!(
        register_original(&provider, 655_201_002, &token)
            .await
            .is_err()
    );
    assert_eq!(start.elapsed(), START_WAIT);
    drop(recovery);
    assert!(
        register_original(&provider, 655_201_002, &token)
            .await
            .is_ok()
    );
}

use crate::services::discord::formatting::ReplaceLongMessageOutcome;
use crate::services::discord::gateway::{GatewayFuture, TurnGateway};
use crate::services::discord::turn_bridge::spawn_turn_bridge;
use crate::services::discord::turn_context::TurnBridgeContext;
use crate::services::discord::{self as discord, Intervention};
use crate::services::turn_orchestrator::DispatchLease;
use poise::serenity_prelude::{MessageId, UserId};
use std::sync::mpsc;

const BODY: &str = "original reader terminal body";
const NEXT: &str = "next queued item executed";

struct RecordingGateway {
    shared: Arc<SharedData>,
    bodies: std::sync::Mutex<Vec<String>>,
    dispatched: std::sync::Mutex<Vec<MessageId>>,
}

impl TurnGateway for RecordingGateway {
    fn send_message<'a>(
        &'a self,
        _channel: ChannelId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        Box::pin(async move {
            self.bodies.lock().unwrap().push(content.to_owned());
            Ok(MessageId::new(655_200_900))
        })
    }
    fn edit_message<'a>(
        &'a self,
        _channel: ChannelId,
        _message: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if content.contains(BODY) {
                self.bodies.lock().unwrap().push(content.to_owned());
            }
            Ok(())
        })
    }
    fn replace_message_with_outcome<'a>(
        &'a self,
        _channel: ChannelId,
        _message: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        Box::pin(async move {
            self.bodies.lock().unwrap().push(content.to_owned());
            Ok(ReplaceLongMessageOutcome::EditedOriginal)
        })
    }
    fn schedule_retry_with_history<'a>(
        &'a self,
        _channel: ChannelId,
        _message: MessageId,
        _text: &'a str,
    ) -> GatewayFuture<'a, ()> {
        Box::pin(async {})
    }
    fn dispatch_queued_turn<'a>(
        &'a self,
        channel: ChannelId,
        intervention: &'a Intervention,
        _request_owner_name: &'a str,
        _has_more: bool,
        _lease: Option<Arc<DispatchLease>>,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async move {
            assert!(
                discord::mailbox_try_start_turn(
                    &self.shared,
                    channel,
                    Arc::new(CancelToken::new()),
                    intervention.author_id,
                    intervention.message_id
                )
                .await
            );
            assert!(
                self.bodies
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|body| body.contains(BODY)),
                "next admission and watcher pause must follow confirmed BODY"
            );
            self.dispatched
                .lock()
                .unwrap()
                .push(intervention.message_id);
            self.send_message(channel, NEXT).await?;
            Ok(())
        })
    }
    fn validate_live_routing<'a>(
        &'a self,
        _channel: ChannelId,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }
    fn requester_mention(&self) -> Option<String> {
        None
    }
    fn can_chain_locally(&self) -> bool {
        false
    }
    fn can_deliver_directly(&self) -> bool {
        true
    }
    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Codex)
    }
}

fn bridge_context(row: InflightTurnState, gateway: Arc<dyn TurnGateway>) -> TurnBridgeContext {
    TurnBridgeContext {
        provider: ProviderKind::Codex,
        gateway,
        channel_id: ChannelId::new(row.channel_id),
        user_msg_id: Some(MessageId::new(row.user_msg_id)),
        user_text_owned: "original request".into(),
        request_owner_name: "fixture".into(),
        role_binding: None,
        adk_session_key: None,
        adk_session_name: None,
        adk_session_info: None,
        adk_cwd: None,
        dispatch_id: None,
        dispatch_kind: None,
        memory_recall_usage: Default::default(),
        context_window_tokens: 0,
        context_compact_percent: 0,
        current_msg_id: Some(MessageId::new(row.current_msg_id)),
        response_sent_offset: 0,
        full_response: String::new(),
        tmux_last_offset: None,
        selector_generation: None,
        new_session_id: None,
        defer_watcher_resume: false,
        reuse_status_panel_message: false,
        completion_tx: None,
        is_external_input_tui_direct: false,
        inflight_state: row,
    }
}

fn row(channel: u64, token: &Arc<CancelToken>) -> InflightTurnState {
    let mut row = InflightTurnState::new(
        ProviderKind::Codex,
        channel,
        None,
        7,
        channel + 1,
        channel + 2,
        "original request".into(),
        Some("fixture-session".into()),
        Some(format!("AgentDesk-codex-{channel}")),
        None,
        None,
        0,
    );
    row.turn_nonce = token.turn_nonce().map(str::to_owned);
    row.runtime_kind = Some(crate::services::agent_protocol::RuntimeHandoffKind::CodexTui);
    row
}

#[tokio::test]
async fn confirmed_original_registers_and_blocks_death_while_n1_rejects_synthetic_birth() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = ChannelId::new(655_203_001);
    let _confirmed = crate::services::tui_o::turn_mode::TestConfirmation::new(channel.get());
    let shared = discord::make_shared_data_for_tests();
    let token = Arc::new(CancelToken::new());
    let row = row(channel.get(), &token);
    let original = register_or_requeue(&shared, &ProviderKind::Codex, &row, &token)
        .await
        .unwrap();
    discord::inflight::save_inflight_state(&row).unwrap();
    let recorder = discord::recovery_engine::o_cut_recorder::start(channel.get()).await;
    let handed_off = discord::tmux_restart_handoff::start_restart_handoff_from_state(
        channel,
        &recorder.http,
        &shared,
        &ProviderKind::Codex,
        row.clone(),
        BODY,
    )
    .await;
    assert!(
        recorder.calls().is_empty(),
        "confirmed death must not take over the placeholder"
    );
    assert_eq!(
        discord::inflight::load_inflight_state(&ProviderKind::Codex, channel.get())
            .unwrap()
            .turn_nonce,
        row.turn_nonce
    );
    assert!(!handed_off);
    assert!(
        original.is_some(),
        "confirmed original execution still registers"
    );
    drop(original);
    discord::inflight::clear_inflight_state(&ProviderKind::Codex, channel.get());
    assert!(
        !discord::tmux::tmux_watcher::liveness::reacquire_watcher_inflight_for_active_stream(
            &ProviderKind::Codex,
            channel,
            "fixture",
            "fixture-output",
            0,
            None,
            None,
            None
        )
    );
    assert!(discord::inflight::load_inflight_state(&ProviderKind::Codex, channel.get()).is_none());
}

#[tokio::test]
async fn actual_dead_original_retains_existing_handoff_and_exact_successor_cleanup_fence() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = ChannelId::new(655_205_001);
    let shared = discord::make_shared_data_for_tests();
    let token = Arc::new(CancelToken::new());
    let row = row(channel.get(), &token);
    let original = register_original(&ProviderKind::Codex, channel.get(), &token)
        .await
        .unwrap();
    discord::inflight::save_inflight_state(&row).unwrap();
    let durable =
        discord::inflight::load_inflight_state(&ProviderKind::Codex, channel.get()).unwrap();
    drop(original);
    let recorder = discord::recovery_engine::o_cut_recorder::start(channel.get()).await;
    assert!(
        discord::tmux_restart_handoff::start_restart_handoff_from_state(
            channel,
            &recorder.http,
            &shared,
            &ProviderKind::Codex,
            durable.clone(),
            BODY
        )
        .await
    );
    assert_eq!(
        recorder.contents(),
        vec![discord::turn_stop::stale_inflight_message("")],
        "Codex hands off only the marker, never the saved partial"
    );
    assert!(discord::inflight::load_inflight_state(&ProviderKind::Codex, channel.get()).is_none());
    let successor_token = Arc::new(CancelToken::new());
    for rebind_origin in [false, true] {
        let mut successor = row.clone();
        successor.rebind_origin = rebind_origin;
        successor.turn_nonce = successor_token.turn_nonce().map(str::to_owned);
        discord::inflight::save_inflight_state(&successor).unwrap();
        assert!(
            !discord::tmux_restart_handoff::start_restart_handoff_from_state(
                channel,
                &recorder.http,
                &shared,
                &ProviderKind::Codex,
                durable.clone(),
                ""
            )
            .await
        );
        assert_eq!(
            discord::inflight::load_inflight_state(&ProviderKind::Codex, channel.get())
                .unwrap()
                .turn_nonce,
            successor.turn_nonce
        );
    }
}

#[tokio::test(start_paused = true)]
async fn recovery_first_timeout_requeues_original_input_and_unwinds_only_its_actor() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = ChannelId::new(655_206_001);
    let mut shared = discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
    let token = Arc::new(CancelToken::new());
    let mut row = row(channel.get(), &token);
    row.set_followup_requeue_context(
        Some("original reply context".into()),
        true,
        false,
        Vec::new(),
        true,
    );
    assert!(
        discord::mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            UserId::new(7),
            MessageId::new(row.user_msg_id)
        )
        .await
    );
    discord::increment_global_active(&shared, "fixture");
    use std::sync::atomic::{AtomicUsize, Ordering};
    let kicks = Arc::new(AtomicUsize::new(0));
    let seen = kicks.clone();
    let _hook = discord::queue_io::set_idle_queue_kick_hook_for_tests(Arc::new(
        move |_, _, candidate, _| {
            let seen = seen.clone();
            Box::pin(async move {
                if candidate == channel {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
                None
            })
        },
    ));
    let recovery = try_recovery(&ProviderKind::Codex, channel.get()).unwrap();
    let start = tokio::time::Instant::now();
    assert!(matches!(
        register_or_requeue(&shared, &ProviderKind::Codex, &row, &token).await,
        Err(true)
    ));
    assert_eq!(start.elapsed(), START_WAIT);
    let snapshot = shared.mailbox(channel).snapshot().await;
    assert!(snapshot.cancel_token.is_none());
    assert_eq!(snapshot.intervention_queue.len(), 1);
    assert_eq!(snapshot.intervention_queue[0].text, row.user_text);
    assert_eq!(
        snapshot.intervention_queue[0].reply_context,
        row.followup_reply_context
    );
    assert!(snapshot.intervention_queue[0].has_reply_boundary);
    assert_eq!(
        snapshot.intervention_queue[0].message_id.get(),
        row.user_msg_id
    );
    assert!(discord::inflight::load_inflight_state(&ProviderKind::Codex, channel.get()).is_none());
    assert!(!is_live(&ProviderKind::Codex, channel.get()));
    tokio::task::yield_now().await;
    assert_eq!(kicks.load(Ordering::SeqCst), 0);
    drop(recovery);
    crate::test_support::wait::poll_within(
        async || {
            (kicks.load(Ordering::SeqCst) == 1)
                .then_some(())
                .ok_or_else(|| "recovery gate release has not kicked".to_owned())
        },
        crate::test_support::wait::WAIT_CAP,
        "unstarted turn resumes on recovery guard drop",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn row_loss_keeps_original_registration_and_blocks_self_heal_until_both_owners_exit() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = ChannelId::new(655_207_001);
    let token = Arc::new(CancelToken::new());
    let producer = register_original(&ProviderKind::Codex, channel.get(), &token)
        .await
        .unwrap();
    let bridge = retain_original(&ProviderKind::Codex, channel.get(), &token);
    assert!(
        !discord::tmux::tmux_watcher::liveness::reacquire_watcher_inflight_for_active_stream(
            &ProviderKind::Codex,
            channel,
            "fixture",
            "fixture-output",
            0,
            None,
            None,
            None
        )
    );
    assert!(discord::inflight::load_inflight_state(&ProviderKind::Codex, channel.get()).is_none());
    drop(bridge);
    assert!(
        try_recovery(&ProviderKind::Codex, channel.get()).is_err(),
        "reader-only protection remains"
    );
    drop(producer);
    assert!(try_recovery(&ProviderKind::Codex, channel.get()).is_ok());
    let successor = register_original(
        &ProviderKind::Codex,
        channel.get(),
        &Arc::new(CancelToken::new()),
    )
    .await
    .unwrap();
    assert!(
        try_recovery(&ProviderKind::Codex, channel.get()).is_err(),
        "old drop must not unregister successor"
    );
    drop(successor);
}

const CODEX_GUARD: &str = "AGENTDESK_CODEX_LIVE_BRIDGE_GUARD";
const CLAUDE_GUARD: &str = "AGENTDESK_CLAUDE_LIVE_BRIDGE_GUARD";

fn set_guard(key: &'static str, value: &str) -> crate::config::TestEnvVarGuard {
    crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(key, value.as_ref())
}

async fn assert_unguarded(provider: &ProviderKind, channel: u64, token: &Arc<CancelToken>) {
    let slot = slot(provider, channel);
    let _held = slot.gate.write().await;
    assert!(
        register_original(provider, channel, token)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!is_live(provider, channel));
    assert!(retain_original(provider, channel, token).is_none());
    assert!(!try_recovery(provider, channel).unwrap().is_guarded());
}

#[tokio::test]
async fn guard_settings_freeze_on_each_providers_first_read() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _off = (set_guard(CODEX_GUARD, "0"), set_guard(CLAUDE_GUARD, "0"));
    let token = Arc::new(CancelToken::new());
    let channel = 655_208_002;
    let codex = &ProviderKind::Codex;
    with_fresh_guard_config(async {
        let on = (set_guard(CODEX_GUARD, "1"), set_guard(CLAUDE_GUARD, "1"));
        let _original = register_original(codex, channel, &token)
            .await
            .unwrap()
            .unwrap();
        drop(on);
        assert!(is_live(codex, channel));
        assert!(try_recovery(codex, channel).is_err());
        assert_unguarded(&ProviderKind::Claude, channel, &token).await;
    })
    .await;
    with_fresh_guard_config(assert_unguarded(codex, channel, &token)).await;
}

#[tokio::test]
async fn off_entries_do_not_register_wait_or_block_existing_recovery() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let _off = set_guard(CODEX_GUARD, "0");
    let provider = ProviderKind::Codex;
    let channel = 655_208_001;
    let token = Arc::new(CancelToken::new());
    with_fresh_guard_config(async {
        assert_unguarded(&provider, channel, &token).await;
        let shared = discord::make_shared_data_for_tests();
        let recorder = discord::recovery_engine::o_cut_recorder::start(channel).await;
        assert!(
            discord::tmux_restart_handoff::start_restart_handoff_from_state(
                ChannelId::new(channel),
                &recorder.http,
                &shared,
                &provider,
                row(channel, &token),
                BODY
            )
            .await
        );
        assert_eq!(
            recorder.contents(),
            vec![discord::turn_stop::stale_inflight_message("")],
            "Codex hands off only the marker, never the saved partial"
        );
    })
    .await;
}

#[tokio::test]
async fn real_bridge_entry_abort_keeps_the_original_reader_registered() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let channel = ChannelId::new(655_209_001);
    let mut shared = discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
    let token = Arc::new(CancelToken::new());
    let original = row(channel.get(), &token);
    assert!(
        discord::mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            UserId::new(7),
            MessageId::new(original.user_msg_id)
        )
        .await
    );
    discord::increment_global_active(&shared, "fixture");
    let producer = register_original(&ProviderKind::Codex, channel.get(), &token)
        .await
        .unwrap();
    let mut incumbent = original.clone();
    incumbent.user_msg_id += 10;
    incumbent.turn_nonce = Some("incumbent".into());
    discord::inflight::save_inflight_state(&incumbent).unwrap();
    let mut context = bridge_context(original, Arc::new(discord::gateway::HeadlessGateway));
    let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
    context.completion_tx = Some(completion_tx);
    let (_tx, rx) = mpsc::channel();
    spawn_turn_bridge(shared, token, rx, context);
    let signal = tokio::time::timeout(Duration::from_secs(5), completion_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        signal,
        discord::turn_context::BridgeCompletionSignal::EntryAborted
    ));
    assert!(try_recovery(&ProviderKind::Codex, channel.get()).is_err());
    drop(producer);
    tokio::time::timeout(Duration::from_secs(5), async {
        while is_live(&ProviderKind::Codex, channel.get()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(try_recovery(&ProviderKind::Codex, channel.get()).is_ok());
}

#[tokio::test]
async fn thread_registration_uses_the_row_channel_and_runtime_learning_keeps_the_same_token() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let token = Arc::new(CancelToken::new());
    let child = 655_210_001;
    let parent = 655_210_002;
    let producer = register_original(&ProviderKind::Codex, child, &token)
        .await
        .unwrap();
    let mut learned = row(child, &token);
    learned.watcher_owner_channel_id = Some(parent);
    learned.output_path = Some("learned-rollout".into());
    learned.session_id = Some("learned-session".into());
    assert!(retain_original(&ProviderKind::Codex, learned.channel_id, &token).is_some());
    assert!(try_recovery(&ProviderKind::Codex, child).is_err());
    assert!(try_recovery(&ProviderKind::Codex, parent).is_ok());
    drop(producer);
}

#[cfg(unix)]
#[tokio::test]
async fn canonical_root_alias_keeps_the_slot_before_and_after_first_row_creation() {
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let _legacy = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let alias_dir = tempfile::tempdir().unwrap();
    let alias = alias_dir.path().join("alias");
    std::os::unix::fs::symlink(root.path(), &alias).unwrap();
    let token = Arc::new(CancelToken::new());
    let channel = 655_211_001;
    let original = register_original(&ProviderKind::Codex, channel, &token)
        .await
        .unwrap();
    let _alias = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        &alias,
    );
    discord::inflight::save_inflight_state(&row(channel, &token)).unwrap();
    assert!(try_recovery(&ProviderKind::Codex, channel).is_err());
    drop(original);
}

#[tokio::test(start_paused = true)]
async fn recovery_first_release_revalidates_actor_and_preserves_successor() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let channel = ChannelId::new(655_212_001);
    let mut shared = discord::make_shared_data_for_tests();
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
    let token = Arc::new(CancelToken::new());
    let original = row(channel.get(), &token);
    assert!(
        discord::mailbox_try_start_turn(
            &shared,
            channel,
            token.clone(),
            UserId::new(7),
            MessageId::new(original.user_msg_id)
        )
        .await
    );
    discord::increment_global_active(&shared, "fixture");
    let recovery = try_recovery(&ProviderKind::Codex, channel.get()).unwrap();
    let start = register_or_requeue(&shared, &ProviderKind::Codex, &original, &token);
    tokio::pin!(start);
    assert!(futures::poll!(&mut start).is_pending());
    let released = discord::mailbox_finish::mailbox_finish_turn_if_matches_episode_started_before_with_actor_without_completion(
        &shared, &ProviderKind::Codex, channel, MessageId::new(original.user_msg_id), original.turn_nonce.clone(), std::time::Instant::now(), Some(token.clone()),
    ).await;
    assert!(released.removed_token.is_some());
    discord::saturating_decrement_global_active(&shared);
    let successor = Arc::new(CancelToken::new());
    let successor_id = MessageId::new(original.user_msg_id + 10);
    assert!(
        discord::mailbox_try_start_turn(
            &shared,
            channel,
            successor.clone(),
            UserId::new(7),
            successor_id
        )
        .await
    );
    discord::increment_global_active(&shared, "fixture successor");
    drop(recovery);
    assert!(matches!(start.await, Err(true)));
    let snapshot = shared.mailbox(channel).snapshot().await;
    assert!(Arc::ptr_eq(
        snapshot.cancel_token.as_ref().unwrap(),
        &successor
    ));
    assert_eq!(snapshot.active_user_message_id, Some(successor_id));
    assert_eq!(snapshot.intervention_queue.len(), 1);
    assert_eq!(
        snapshot.intervention_queue[0].message_id.get(),
        original.user_msg_id
    );
    assert!(!is_live(&ProviderKind::Codex, channel.get()));
}

#[tokio::test]
async fn other_providers_do_not_register_or_block_recovery() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let token = Arc::new(CancelToken::new());
    assert_unguarded(&ProviderKind::Antigravity, 655_213_001, &token).await;
}

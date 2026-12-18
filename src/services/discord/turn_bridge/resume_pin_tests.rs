use crate::services::discord::gateway::TurnGateway;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::tmux_watcher_registry::WatcherClaimIncarnation;
use crate::services::discord::turn_bridge::finalize_epilogue::resume_pinned_watcher;
use crate::services::discord::turn_context::TurnBridgeContext;
use crate::services::discord::{SharedData, TmuxWatcherHandle};
use crate::services::memory::TokenUsage;
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};
use std::sync::mpsc;
use std::sync::{Arc, atomic::Ordering};

fn handle() -> TmuxWatcherHandle {
    TmuxWatcherHandle {
        tmux_session_name: "C1-source".into(),
        output_path: "/C1-source.jsonl".into(),
        paused: Arc::new(AtomicBool::new(true)),
        resume_offset: Arc::new(std::sync::Mutex::new(None)),
        cancel: Arc::new(AtomicBool::new(false)),
        pause_epoch: Arc::new(AtomicU64::new(0)),
        turn_delivered: Arc::new(AtomicBool::new(true)),
        last_heartbeat_ts_ms: Arc::new(AtomicI64::new(
            crate::services::discord::tmux_watcher_now_ms(),
        )),
    }
}
fn copy_handle(h: &TmuxWatcherHandle) -> TmuxWatcherHandle {
    TmuxWatcherHandle {
        tmux_session_name: h.tmux_session_name.clone(),
        output_path: h.output_path.clone(),
        paused: h.paused.clone(),
        resume_offset: h.resume_offset.clone(),
        cancel: h.cancel.clone(),
        pause_epoch: h.pause_epoch.clone(),
        turn_delivered: h.turn_delivered.clone(),
        last_heartbeat_ts_ms: h.last_heartbeat_ts_ms.clone(),
    }
}
fn unchanged(h: &TmuxWatcherHandle) {
    assert_eq!(*h.resume_offset.lock().unwrap(), None);
    assert!(h.paused.load(Ordering::Acquire));
    assert!(h.turn_delivered.load(Ordering::Acquire));
}
fn capture(shared: &SharedData, path: &str) -> Option<WatcherClaimIncarnation> {
    WatcherClaimIncarnation::capture_for_source(
        &shared.tmux_watchers,
        "C1-source",
        std::path::Path::new(path),
    )
}

#[test]
fn c1_cancelled_registered_pin_leaves_all_effects_untouched() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let h = handle();
    shared
        .tmux_watchers
        .insert(ChannelId::new(580803), copy_handle(&h));
    let pin = capture(&shared, "/C1-source.jsonl").unwrap();
    h.cancel.store(true, Ordering::Release);
    assert!(!resume_pinned_watcher(
        &shared.tmux_watchers,
        Some(&pin),
        902
    ));
    assert!(capture(&shared, "/C1-source.jsonl").is_none());
    unchanged(&h);
}

#[test]
fn c1_actual_postlude_resume_pin_runtime_proof() {
    actual_postlude_runtime_proof();
}

fn actual_postlude_runtime_proof() {
    let _boot = crate::services::tui_o::cutover::test_override::force_channels(&[]);
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let shared = crate::services::discord::make_shared_data_for_tests();
        let owner = ChannelId::new(580899);
        let (_, rx) = mpsc::channel();
        let clear_fence = tokio::sync::OnceCell::new();
        let _rx = crate::services::discord::turn_bridge::bridge_entry_persist::capture_bridge_clear_fence(&shared, owner, rx, &clear_fence).await;
        let h = handle();
        shared.tmux_watchers.insert(owner, copy_handle(&h));
        let pin = capture(&shared, "/C1-source.jsonl").unwrap();
        let _ = shared.mailbox(owner);
        let durable = InflightTurnState::new(ProviderKind::Codex, owner.get(), None, 1, 2, 0, String::new(), None, None, None, None, 0);
        let gateway: Arc<dyn TurnGateway> = Arc::new(crate::services::discord::gateway::HeadlessGateway);
        let mut bridge = TurnBridgeContext { provider: ProviderKind::Codex,
gateway: gateway.clone(),
channel_id: owner,
user_msg_id: None,
user_text_owned: String::new(),
request_owner_name: String::new(),
role_binding: None,
adk_session_key: None,
adk_session_name: None,
adk_session_info: None,
adk_cwd: None,
dispatch_id: None,
dispatch_kind: None,
memory_recall_usage: TokenUsage::default(),
context_window_tokens: 0,
context_compact_percent: 0,
current_msg_id: None,
response_sent_offset: 0,
full_response: String::new(),
tmux_last_offset: None,
selector_generation: None,
new_session_id: None,
defer_watcher_resume: false,
reuse_status_panel_message: false,
completion_tx: None,
is_external_input_tui_direct: false,
inflight_state: durable.clone(), };
        let future = crate::services::discord::turn_bridge::resume_pin_tests::completion_postlude_fixture(
            &mut bridge, durable, &shared, pin, clear_fence, None,
        );
        tokio::pin!(future);
        // Poll the real caller through its resume effect; stop before unrelated downstream work.
        tokio::select! {
            _ = &mut future => {},
            _ = async { while h.resume_offset.lock().unwrap().is_none() { tokio::task::yield_now().await; } } => {},
            _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {},
        }
        assert_eq!(*h.resume_offset.lock().unwrap(), Some(580899), "actual completion caller must carry source pin");
        assert!(!h.paused.load(Ordering::Acquire));
        assert!(h.turn_delivered.load(Ordering::Acquire));
    });
}

use crate::services::agent_protocol::StreamMessage;
use crate::services::discord::gateway::TurnGateway;
use crate::services::discord::inflight::InflightTurnState;
use crate::services::discord::tmux_watcher_registry::WatcherClaimIncarnation;
use crate::services::discord::turn_bridge::TurnBridgeContext;
use crate::services::discord::turn_bridge::finalize_epilogue::resume_pinned_watcher;
use crate::services::discord::{SharedData, TmuxWatcherHandle};
use crate::services::memory::TokenUsage;
use crate::services::provider::{CancelToken, ProviderKind};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};
use std::sync::mpsc;
use std::sync::{Arc, atomic::Ordering};

pub(in crate::services::discord) use crate::services::discord::turn_bridge::resume_pin_tests::probes::*;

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
fn c1_missing_and_idle_tail_mismatch_never_resume_latest() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    assert!(capture(&shared, "/C1-source.jsonl").is_none());
    let h = handle();
    shared
        .tmux_watchers
        .insert(ChannelId::new(580801), copy_handle(&h));
    // Process/no-handoff and Claude idle-tail path mismatch both lack a source pin.
    for pin in [None, capture(&shared, "/different-transcript.jsonl")] {
        assert!(pin.is_none());
        assert!(!resume_pinned_watcher(
            &shared.tmux_watchers,
            pin.as_ref(),
            900
        ));
        unchanged(&h);
    }
    assert!(
        WatcherClaimIncarnation::capture_for_source(
            &shared.tmux_watchers,
            "other-tmux",
            std::path::Path::new("/C1-source.jsonl")
        )
        .is_none()
    );
}

#[test]
fn c1_synthetic_and_handoff_stale_pins_leave_replacement_untouched() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let owner = ChannelId::new(580802);
    let a = handle();
    shared.tmux_watchers.insert(owner, copy_handle(&a));
    let synthetic = capture(&shared, "/C1-source.jsonl").unwrap();
    let mut handoff = None;
    crate::services::discord::turn_bridge::runtime_handoff_loop::adopt_claimed_watcher_delivery_marker(&mut handoff, &synthetic);
    let b = handle();
    shared.tmux_watchers.insert(owner, copy_handle(&b));
    for pin in [Some(synthetic), handoff] {
        assert!(!resume_pinned_watcher(
            &shared.tmux_watchers,
            pin.as_ref(),
            901
        ));
        unchanged(&b);
        unchanged(&a);
    }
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
fn c1_same_synthetic_and_handoff_pin_resume_without_clearing_marker() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let h = handle();
    shared
        .tmux_watchers
        .insert(ChannelId::new(580804), copy_handle(&h));
    let pin = capture(&shared, "/C1-source.jsonl").unwrap();
    let mut handoff = None;
    crate::services::discord::turn_bridge::runtime_handoff_loop::adopt_claimed_watcher_delivery_marker(&mut handoff, &pin);
    for (pin, offset) in [(Some(pin), 903), (handoff, 904)] {
        h.paused.store(true, Ordering::Release);
        assert!(resume_pinned_watcher(
            &shared.tmux_watchers,
            pin.as_ref(),
            offset
        ));
        assert_eq!(*h.resume_offset.lock().unwrap(), Some(offset));
        assert!(!h.paused.load(Ordering::Acquire));
        assert!(h.turn_delivered.load(Ordering::Acquire));
    }
}

#[test]
fn c1_poisoned_resume_lock_does_not_unpause() {
    let shared = crate::services::discord::make_shared_data_for_tests();
    let h = handle();
    shared
        .tmux_watchers
        .insert(ChannelId::new(580805), copy_handle(&h));
    let pin = capture(&shared, "/C1-source.jsonl").unwrap();
    let _ = std::panic::catch_unwind(|| {
        let _guard = h.resume_offset.lock().unwrap();
        panic!("poison resume mutex");
    });
    assert!(!resume_pinned_watcher(
        &shared.tmux_watchers,
        Some(&pin),
        905
    ));
    assert!(h.paused.load(Ordering::Acquire));
    assert_eq!(*h.resume_offset.lock().unwrap_err().into_inner(), None);
    assert!(h.turn_delivered.load(Ordering::Acquire));
}

#[test]
fn sa2_capture_hands_off_owned_provider_receiver() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
            let (tx, rx) = mpsc::channel();
            drop(tx);
            let fence = tokio::sync::OnceCell::new();
            let mut rx =
                crate::services::discord::turn_bridge::bridge_entry_persist::capture_bridge_clear_fence(&shared, ChannelId::new(580899), rx, &fence)
                    .await;
            assert!(rx.recv().await.is_none());
        });
}

#[test]
fn c1_actual_postlude_resume_pin_runtime_proof() {
    actual_postlude_runtime_proof(None, "own");
}

#[test]
fn sa2_actual_postlude_to_executor_pg() {
    for response in ["오늘 브리핑입니다", "NO_REPLY"] {
        actual_postlude_runtime_proof(Some(response), "own");
    }
}

#[test]
fn sa2_actual_postlude_keeps_a_thread_result_in_its_conversation_pg() {
    // A per-run result shown on its own thread is talk there; a silent per-run one is not.
    for case in ["per_run_thread", "per_run_silent"] {
        actual_postlude_runtime_proof(Some("오늘 브리핑입니다"), case);
    }
}

#[test]
fn sa2_actual_postlude_rejects_cancelled_pg() {
    for case in ["cancelled", "token_cancelled"] {
        actual_postlude_runtime_proof(Some("NO_REPLY"), case);
    }
}

#[test]
fn sa2_actual_postlude_rejects_foreign_or_stale_pg() {
    for case in [
        "clear",
        "failed_capture",
        "foreign_attempt",
        "replacement",
        "bridge_own",
        "bridge_clear",
        "bridge_channel",
    ] {
        actual_postlude_runtime_proof(Some("NO_REPLY"), case);
    }
}

fn actual_postlude_runtime_proof(response: Option<&str>, case: &str) {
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
        use crate::db::session_transcripts::record_channel_clear_boundary;
        use crate::services::discord::health::routine_ports::build_routine_agent_executor;
        use crate::services::routines::{NewRoutine, RoutineStore};
        let db = if response.is_some() { Some(crate::dispatch::test_support::DispatchPostgresTestDb::create("sa2_postlude", "SA2 actual caller").await) } else { None };
        let pool = if let Some(db) = &db { Some(db.connect_and_migrate_with_max_connections(4).await) } else { None };
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool.clone());
        let owner = ChannelId::new(580899);
        let channel = owner.get().to_string();
        let turn_id = format!("discord:{channel}:9001");
        let (store, run_id) = if let Some(pool) = &pool {
            let store = RoutineStore::new_with_timezone_and_checkpoint_limit(Arc::new(pool.clone()), "UTC", 1024);
            let routine = store.attach_routine(NewRoutine { agent_id: None, fallback_agent_id: None, max_retries: None, script_ref: "fixture".into(), name: "fixture".into(), status: None, execution_strategy: "fresh".into(), schedule: None, next_due_at: None, checkpoint: None, discord_thread_id: None, timeout_secs: None }).await.unwrap();
            let run = store.claim_run_now(&routine.id).await.unwrap().unwrap();
            let thread = if case == "foreign_attempt" { "sibling" } else { &channel };
            // `replacement`: the in-flight run already moved on to a later turn id.
            let started = if case == "replacement" { format!("{turn_id}:replacement") } else { turn_id.clone() };
            assert!(store.mark_agent_turn_started(&run.run_id, &started, Some(serde_json::json!({"channel_id": channel, "discord_thread_id": thread})), "fixture", "fresh").await.unwrap());
            record_channel_clear_boundary(Some(pool), &channel).await.unwrap();
            crate::services::discord::session_runtime::rebind_channel_session(&shared, &ProviderKind::Codex, owner, root.path().to_str().unwrap(), "live-session").await;
            (Some(store), run.run_id)
        } else { (None, String::new()) };
        // `failed_capture`: the bridge observed nothing, so it carries the -1 sentinel.
        let observer = if case == "failed_capture" { crate::services::discord::make_shared_data_for_tests_with_storage(None) } else { shared.clone() };
        let (_, rx) = mpsc::channel();
        let clear_fence = tokio::sync::OnceCell::new();
        let _rx = crate::services::discord::turn_bridge::bridge_entry_persist::capture_bridge_clear_fence(&observer, owner, rx, &clear_fence).await;
        if case == "clear" { record_channel_clear_boundary(pool.as_ref(), &channel).await.unwrap(); }
        let h = handle();
        shared.tmux_watchers.insert(owner, copy_handle(&h));
        let pin = capture(&shared, "/C1-source.jsonl").unwrap();
        let _mailbox = shared.mailbox(owner);
        let mut durable = InflightTurnState::new(ProviderKind::Codex, owner.get(), None, 1, 2, 0, String::new(), None, None, None, None, 0);
        if case.starts_with("per_run_") {
            use crate::services::discord::routine_presentation::ProcessThread;
            durable.routine_presentation = durable.routine_presentation.clone().isolate_run();
            durable.routine_presentation.process_thread = (case == "per_run_thread").then(|| ProcessThread { parent_channel_id: 1, channel_id: owner.get(), provider: "codex".into(), turn_nonce: "fixture".into() });
        }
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
new_session_id: None,
defer_watcher_resume: false,
reuse_status_panel_message: false,
completion_tx: None,
is_external_input_tui_direct: false,
inflight_state: durable.clone(), };
        if case.starts_with("bridge_") {

            bridge.user_msg_id = Some(MessageId::new(9001));
            bridge.user_text_owned = "브리핑".into();
            bridge.adk_session_key = Some("isolated-routine-attempt".into());
            bridge.inflight_state.user_msg_id = 9001;
            bridge.inflight_state.session_key = Some("isolated-routine-attempt".into());
            let token = Arc::new(CancelToken::from_persisted_turn_nonce(bridge.inflight_state.turn_nonce.clone()));
            crate::services::discord::inflight::save_inflight_state(&bridge.inflight_state).unwrap();
            let (completed_tx, completed_rx) = tokio::sync::oneshot::channel();
            bridge.completion_tx = Some(completed_tx);
            shared.tmux_watchers.remove(&owner);
            let (captured_tx, captured_rx) = tokio::sync::oneshot::channel();
            let (resume_tx, resume_rx) = tokio::sync::oneshot::channel();
            *BRIDGE_CAPTURE_PROBE.lock().unwrap() = Some((owner, captured_tx, resume_rx));
            *WRONG_CAPTURE_CHANNEL.lock().unwrap() = (case == "bridge_channel").then_some(owner);
            let (tx, rx) = mpsc::channel();
            let start_bridge = crate::services::discord::turn_bridge::spawn_turn_bridge;
            start_bridge(shared.clone(), token, rx, bridge);
            tokio::time::timeout(std::time::Duration::from_secs(10), captured_rx).await.unwrap().unwrap();
            if case == "bridge_clear" { record_channel_clear_boundary(pool.as_ref(), &channel).await.unwrap(); }
            resume_tx.send(()).unwrap();
            tx.send(StreamMessage::Done { result: "NO_REPLY".into(), session_id: Some("routine-provider-session".into()) }).unwrap();
            drop(tx);
            // Stand in for the delivery worker, not for bridge/postlude execution.
            let worker = async {
                loop {
                    sqlx::query("UPDATE message_outbox SET status='sent', sent_at=NOW() WHERE status='pending'")
                        .execute(pool.as_ref().unwrap()).await.unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            };
            tokio::select! {
                result = tokio::time::timeout(std::time::Duration::from_secs(10), completed_rx) => { result.unwrap().unwrap(); },
                _ = worker => unreachable!(),
            }
            let pairs = crate::db::session_transcripts::fetch_recent_channel_pairs(pool.as_ref().unwrap(), &channel, 10).await.unwrap();
            assert_eq!(pairs.len(), usize::from(case == "bridge_own"), "actual bridge case={case}");
            drop((shared, store));
            pool.as_ref().unwrap().close().await;
            db.unwrap().drop().await;
            return;
        }
        let future = crate::services::discord::turn_bridge::resume_pin_tests::completion_postlude_fixture(
            &mut bridge, durable, &shared, pin, clear_fence, response.map(|body| (body, turn_id, case)),
        );
        if let Some(response) = response {
            // A foreign mailbox/watcher must retain its live channel state even on success.
            assert!(_mailbox.try_start_turn(Arc::new(CancelToken::new()), UserId::new(2), MessageId::new(3)).await);
            tokio::time::timeout(std::time::Duration::from_secs(10), future).await.unwrap();
            let session = shared.core.lock().await.sessions.get(&owner).unwrap().clone();
            assert_eq!((session.session_id.as_deref(), session.history.len()), (Some("live-session"), 0));
            unchanged(&h);
            assert_eq!(_mailbox.snapshot().await.active_user_message_id, Some(MessageId::new(3)));
            let pool = pool.as_ref().unwrap();
            let pairs = crate::db::session_transcripts::fetch_recent_channel_pairs(pool, &channel, 10).await.unwrap();
            assert_eq!(pairs.iter().map(|pair| &*pair.assistant_message).collect::<Vec<_>>(), if matches!(case, "own" | "per_run_thread") { vec![response] } else { vec![] }, "case={case}");
            let outcomes = build_routine_agent_executor(Arc::new(pool.clone()), None, 1800).poll_agent_runs(store.as_ref().unwrap(), 10, false).await.unwrap();
            let completes = case == "own" || case.starts_with("per_run_");
            assert_eq!(outcomes.len(), usize::from(completes), "case={case}");
            if completes { assert_eq!((&*outcomes[0].run_id, &*outcomes[0].status), (&*run_id, "succeeded")); }
            drop((shared, store));
            pool.close().await;
            db.unwrap().drop().await;
            return;
        }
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

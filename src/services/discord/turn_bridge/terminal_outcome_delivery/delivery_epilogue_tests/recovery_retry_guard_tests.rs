//! Host guard on the auto-retry reset: the session-died recovery handler, and a resume
//! failure driven through terminal delivery and the completion postlude.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::recovery_retry::{
    RecoveryRetryContext, RecoveryRetryMessage, RecoveryRetryOutcome, RecoveryRetryState,
    handle_recovery_retry,
};
pub(super) use super::super::recovery_retry_guard_test_support::assert_completed_summary;
pub(crate) use super::super::recovery_retry_guard_test_support::{
    assert_body_and_summary, resumable_session,
};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record, wire};
use crate::services::discord::inflight::seed_session_row;
use crate::services::provider::CancelToken;

pub(super) fn assert_terminal_publications(driver: &TerminalDeliveryDriver, summary: bool) {
    let bodies = driver.published_bodies.lock().unwrap();
    assert_eq!(driver.completed_publications(), bodies.len());
    assert_body_and_summary(&bodies, DRIVER_BODY, summary);
}

pub(super) fn assert_panel_completion_publications(
    driver: &TerminalDeliveryDriver,
    o_channel: bool,
) {
    if o_channel {
        assert_eq!(driver.completed_publications(), 0);
        assert!(driver.published_bodies.lock().unwrap().is_empty());
    } else {
        assert_terminal_publications(driver, true);
    }
}

/// Counts retry-with-history scheduling and records the placeholder edits and replacements.
struct RetryCounter(Arc<AtomicUsize>, Arc<Mutex<Vec<String>>>);

impl TurnGateway for RetryCounter {
    fn send_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        _content: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        panic!("recovery retry must not send a message")
    }

    fn send_notice_once<'a>(
        &'a self,
        _channel_id: ChannelId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        assert_completed_summary(content);
        self.1.lock().unwrap().push(content.to_string());
        Box::pin(async { Ok(MessageId::new(DRIVER_FALLBACK_ANCHOR_MSG_ID)) })
    }

    fn edit_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        _message_id: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.1.lock().unwrap().push(content.to_string());
        Box::pin(async { Ok(()) })
    }

    fn replace_message_with_outcome<'a>(
        &'a self,
        _channel_id: ChannelId,
        _message_id: MessageId,
        content: &'a str,
    ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        self.1.lock().unwrap().push(content.to_string());
        Box::pin(async { Ok(ReplaceLongMessageOutcome::EditedOriginal) })
    }

    fn schedule_retry_with_history<'a>(
        &'a self,
        _channel_id: ChannelId,
        _user_message_id: MessageId,
        _user_text: &'a str,
    ) -> GatewayFuture<'a, ()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }

    fn dispatch_queued_turn<'a>(
        &'a self,
        _channel_id: ChannelId,
        _intervention: &'a Intervention,
        _request_owner_name: &'a str,
        _has_more_queued_turns: bool,
        _dispatch_lease: Option<Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> GatewayFuture<'a, Result<(), String>> {
        panic!("recovery retry must not dispatch a queued turn")
    }

    fn validate_live_routing<'a>(
        &'a self,
        _channel_id: ChannelId,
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
        Some(ProviderKind::Claude)
    }
}

#[tokio::test]
async fn replay_hold_session_died_recovery_preserves_body_and_session_pg() {
    let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let version: String = sqlx::query_scalar("SELECT version()")
        .fetch_one(&pool)
        .await
        .expect("mandatory postgres fixture");
    eprintln!("replay_hold session-died real-PG fixture: {version}");
    Arc::get_mut(&mut driver.shared).unwrap().pg_pool = Some(pool.clone());
    let shared = driver.shared.clone();
    let channel_id = ChannelId::new(DRIVER_CHANNEL_ID);
    let mut session = resumable_session();
    session.channel_name = Some("replay-held-recovery".to_string());
    shared
        .core
        .lock()
        .await
        .sessions
        .insert(channel_id, session);
    let _mailbox = shared.mailbox(channel_id);
    let key = crate::services::discord::adk_session::build_adk_session_key(
        &shared,
        channel_id,
        &ProviderKind::Claude,
        None,
    )
    .await
    .expect("channel session key");
    crate::services::discord::inflight::seed_session_row_keyed(
        &pool,
        &key,
        DRIVER_CHANNEL_ID,
        None,
    )
    .await;

    let scheduled = Arc::new(AtomicUsize::new(0));
    let edits = Arc::new(Mutex::new(Vec::new()));
    let (mut ctx, mut state) = driver.parts();
    ctx.recovery_retry = true;
    state.gateway = Arc::new(RetryCounter(scheduled.clone(), edits.clone()));
    state
        .cancel_token
        .bind_unmanaged_session_name(DRIVER_TMUX_SESSION);
    state.adk_session_key = Some(key);
    state.full_response = "held partial answer".to_string();
    state.new_session_id = Some("held-session-id".to_string());
    state.new_raw_provider_session_id = Some("held-raw-id".to_string());
    state.inflight_state.session_id = state.new_session_id.clone();
    state.inflight_state.full_response = state.full_response.clone();
    state.inflight_state.replay_hold_reasons = vec!["started_unclassified".to_string()];
    state.terminal_full_replay_cleanup_msg_ids.clear();
    let exit_reason =
        crate::services::tmux_common::session_temp_path(DRIVER_TMUX_SESSION, "exit_reason");
    assert!(!std::path::Path::new(&exit_reason).exists());

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_target(true)
        .with_ansi(false)
        .without_time()
        .with_writer(CapturingWriter(buffer.clone()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber_guard = tracing::subscriber::set_default(subscriber);
    let output = tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state))
        .await
        .expect("held terminal recovery finishes");

    assert_eq!(output.full_response, "held partial answer");
    assert_eq!(output.new_session_id.as_deref(), Some("held-session-id"));
    assert_eq!(
        output.new_raw_provider_session_id.as_deref(),
        Some("held-raw-id")
    );
    assert_eq!(
        output.inflight_state.session_id.as_deref(),
        Some("held-session-id")
    );
    assert_eq!(
        output.inflight_state.replay_hold_reasons,
        ["started_unclassified"]
    );
    assert_eq!(output.auto_retry, AutoRetry::default());
    assert_eq!(scheduled.load(Ordering::SeqCst), 0);
    assert!(
        !edits
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.contains("자동으로 이어갑니다"))
    );
    assert_eq!(
        shared.core.lock().await.sessions[&channel_id]
            .session_id
            .as_deref(),
        Some("sid-core")
    );
    assert!(!std::path::Path::new(&exit_reason).exists());
    let logs = String::from_utf8(buffer.lock().unwrap().clone()).expect("captured UTF-8 logs");
    let warning = logs
        .lines()
        .find(|line| line.contains("session died during recovery of a held request; not retried"))
        .expect("held recovery warning");
    assert!(
        warning.contains(
            "agentdesk::services::discord::turn_bridge::terminal_outcome_delivery::recovery_retry"
        ),
        "{warning}"
    );
    assert!(
        warning.contains(&format!("channel_id={DRIVER_CHANNEL_ID}")),
        "{warning}"
    );
    assert!(
        warning.contains("reasons=[\"started_unclassified\"]"),
        "{warning}"
    );
    pool.close().await;
    db.drop().await;
}

/// How the turn's resume failure surfaces to terminal delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    /// Reported in the output.
    Reported,
    /// A quick empty exit with no `Init` handshake.
    QuickExit,
    /// The session died during restart recovery.
    RecoveryRetry,
    /// An empty response whose output file holds the stale-resume result.
    OutputFile,
}

/// The stored row behind the turn's own session key.
#[derive(Clone, Copy, Debug)]
enum StoredRow {
    Legacy,
    Bound,
    Missing,
}

/// What a resume-failure turn left behind once the completion postlude finished.
#[derive(Debug, PartialEq, Eq)]
struct TurnEnd {
    requeued: usize,
    continue_notice: bool,
    inflight_kept: bool,
    core_sid: Option<String>,
    /// DB provider-id clears issued by terminal delivery, and by the whole turn.
    db_clears: (usize, usize),
    persisted_sid: bool,
}

type ApiCalls = Arc<Mutex<Vec<(String, String)>>>;

// A resume failure from any trigger, driven through terminal delivery and the completion
// postlude the way the bridge threads them.
async fn resume_failure_turn(
    row: StoredRow,
    with_user_message: bool,
    trigger: Trigger,
    api: &ApiCalls,
) -> TurnEnd {
    // The driver holds the shared test-env lock, which comes before the database lock.
    let mut driver = TerminalDeliveryDriver::new(ReplaceBehaviour::Edited, 1);
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    Arc::get_mut(&mut driver.shared).unwrap().pg_pool = Some(pool.clone());
    let shared = driver.shared.clone();
    let channel_id = ChannelId::new(DRIVER_CHANNEL_ID);
    let mut session = resumable_session();
    session.channel_name = Some("p4c3w1-resume".to_string());
    shared
        .core
        .lock()
        .await
        .sessions
        .insert(channel_id, session);
    let _mailbox = shared.mailbox(channel_id);
    // The channel's own key, so completion owns the channel session effects.
    let key = crate::services::discord::adk_session::build_adk_session_key(
        &shared,
        channel_id,
        &ProviderKind::Claude,
        None,
    );
    let key = key.await.expect("channel session key");
    let bound = wire(&record(
        &owner(&DRIVER_CHANNEL_ID.to_string()),
        "n1",
        HostedState::Bound,
    ));
    let raw = match row {
        StoredRow::Legacy => Some(None),
        StoredRow::Bound => Some(Some(bound)),
        StoredRow::Missing => None,
    };
    if let Some(raw) = raw {
        crate::services::discord::inflight::seed_session_row_keyed(
            &pool,
            &key,
            DRIVER_CHANNEL_ID,
            raw,
        )
        .await;
    }

    let scheduled = Arc::new(AtomicUsize::new(0));
    let edits = Arc::new(Mutex::new(Vec::new()));
    let (mut ctx, mut state) = driver.parts();
    ctx.user_msg_id = with_user_message.then_some(MessageId::new(DRIVER_USER_MSG_ID));
    state.gateway = Arc::new(RetryCounter(scheduled.clone(), edits.clone()));
    state
        .cancel_token
        .bind_unmanaged_session_name(DRIVER_TMUX_SESSION);
    state.adk_session_key = Some(key);
    match trigger {
        Trigger::QuickExit => {
            ctx.had_prior_session_id_at_turn_start = true;
            ctx.session_handshake_seen = false;
            ctx.rx_disconnected = true;
            state.full_response = String::new();
        }
        Trigger::Reported => {
            state.resume_failure_detected = true;
            state.full_response = "No conversation found with session ID".to_string();
        }
        Trigger::RecoveryRetry => {
            ctx.recovery_retry = true;
            state.full_response = "partial".to_string();
        }
        Trigger::OutputFile => {
            let path = std::env::temp_dir().join(format!("w2a-stale-{}.jsonl", std::process::id()));
            let line =
                r#"{"type":"result","is_error":true,"result":"Error: No conversation found"}"#;
            std::fs::write(&path, format!("{line}\n")).unwrap();
            state.inflight_state.output_path = Some(path.display().to_string());
            state.inflight_state.last_offset = 0;
            state.full_response = String::new();
        }
    }
    state.new_session_id = Some("sid-turn".to_string());
    state.new_raw_provider_session_id = Some("raw-turn".to_string());
    state.inflight_state.session_id = Some("sid-turn".to_string());
    state.terminal_full_replay_cleanup_msg_ids.clear();
    let output = tokio::time::timeout(DRIVER_TIMEOUT, run_terminal_outcome_delivery(ctx, state));
    let output = output.await.expect("terminal delivery finishes");
    // Scheduling runs on a spawned task; a turn that queued nothing never spawns one.
    for _ in 0..200 {
        if scheduled.load(Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let clears = |api: &ApiCalls| {
        let calls = api.lock().unwrap();
        let clear = "/api/dispatched-sessions/clear-session-id";
        calls.iter().filter(|(path, _)| path == clear).count()
    };
    let terminal_clears = clears(api);
    let expects_summary = output.terminal_delivery_committed
        && output.status_panel_terminal_committed
        && output.bridge_should_emit_completion;
    run_bridge_postlude(&driver, output, trigger).await;
    assert_eq!(
        edits
            .lock()
            .unwrap()
            .iter()
            .filter(|text| text.starts_with("-# "))
            .count(),
        usize::from(expects_summary),
        "one notice only after the committed terminal projection"
    );

    let core_sid = shared.core.lock().await.sessions[&channel_id]
        .session_id
        .clone();
    let inflight = crate::services::discord::inflight::load_inflight_state_read_only(
        &ProviderKind::Claude,
        DRIVER_CHANNEL_ID,
    );
    let persisted_sid = api.lock().unwrap().iter().any(|(path, body)| {
        path == "/api/dispatched-sessions/webhook" && body.contains("\"sid-turn\"")
    });
    let end = TurnEnd {
        requeued: scheduled.load(Ordering::SeqCst),
        continue_notice: edits
            .lock()
            .unwrap()
            .iter()
            .any(|e| e.contains("자동으로 이어갑니다")),
        inflight_kept: inflight.is_some(),
        core_sid,
        db_clears: (terminal_clears, clears(api)),
        persisted_sid,
    };
    api.lock().unwrap().clear();
    pool.close().await;
    db.drop().await;
    drop(driver);
    end
}

// Mirrors how the bridge hands terminal delivery's output to the completion postlude.
#[rustfmt::skip]
async fn run_bridge_postlude(driver: &TerminalDeliveryDriver, output: TerminalOutcomeDeliveryOutput, trigger: Trigger) {
    let (rx_disconnected, recovery_retry) = (trigger == Trigger::QuickExit, trigger == Trigger::RecoveryRetry);
    use super::super::super::{completion_postlude as postlude, guards};
    let channel_id = ChannelId::new(DRIVER_CHANNEL_ID);
    let (_, rx) = std::sync::mpsc::channel();
    let fence = tokio::sync::OnceCell::new();
    let _ = super::super::super::capture_bridge_clear_fence(&driver.shared, channel_id, rx, &fence).await;
    let user_id = output.inflight_state.user_msg_id;
    let mut completion_guard = guards::CompletionGuard::for_completion_test(driver.shared.clone(), channel_id, user_id);
    output.handoff_completion_authority(&mut completion_guard);
    let inflight_guard = guards::InflightCleanupGuard::for_completion_test(&output.inflight_state, driver.shared.token_hash.clone());
    let ctx = postlude::CompletionPostludeContext {
        shared_owned: output.shared_owned, gateway: output.gateway, channel_id,
        provider: output.provider, cancel_token: output.cancel_token,
        user_msg_id: (user_id != 0).then(|| MessageId::new(user_id)), turn_id: output.turn_id,
        request_owner_name: String::new(), final_session_status: "idle", status_panel_started_at: 0,
        has_queued_turns: false, defer_watcher_resume: true, can_chain_locally: true,
        single_message_panel_footer_mode: false, is_external_input_tui_direct: false,
        context_window_tokens: 0, context_compact_percent: 0,
        clear_fence: fence.into_inner().unwrap(), turn_start: output.turn_start,
    };
    let state = postlude::CompletionPostludeState {
        watcher_delivery_pin: driver.parts().0.watcher_delivery_pin,
        full_response: output.full_response, user_text_owned: output.user_text_owned,
        role_binding: None, adk_session_key: output.adk_session_key, adk_session_name: None,
        adk_session_info: None, adk_cwd: output.adk_cwd, dispatch_id: output.dispatch_id,
        dispatch_kind: None, new_session_id: output.new_session_id,
        new_raw_provider_session_id: output.new_raw_provider_session_id,
        status_panel_terminal_committed: output.status_panel_terminal_committed,
        bridge_should_emit_completion: output.bridge_should_emit_completion,
        current_msg_id: MessageId::new(DRIVER_CURRENT_MSG_ID), status_panel_msg_id: None,
        last_status_panel_text: String::new(),
        completion_footer_terminal_text: output.completion_footer_terminal_text,
        busy_requeue_outcome: output.busy_requeue_outcome, auto_retry: output.auto_retry,
        spin_idx: 0, status_panel_generation: 0,
        preserve_inflight_for_cleanup_retry: output.preserve_inflight_for_cleanup_retry,
        tmux_last_offset: None, watcher_owner_channel_id: channel_id,
        bridge_relay_delegated_to_watcher: false, is_prompt_too_long: false,
        resume_failure_detected: output.resume_failure_detected, recovery_retry,
        rx_disconnected, tmux_handed_off: false, bridge_output_owner: None,
        terminal_delivery_committed: output.terminal_delivery_committed,
        terminal_session_reset_required: false, transcript_events: Vec::new(),
        accumulated_input_tokens: 0, accumulated_cache_create_tokens: 0,
        accumulated_cache_read_tokens: 0, accumulated_output_tokens: 0,
        accumulated_memory_input_tokens: 0, accumulated_memory_output_tokens: 0,
        input_not_submitted: false,
        transport_error: false, provider_failure: false, api_friction_reports: output.api_friction_reports, cancelled: false,
        restart_followup_pending: None,
        bridge_skip_holder_owns_inflight: output.bridge_skip_holder_owns_inflight,
        completion_guard, inflight_guard, inflight_state: output.inflight_state,
    };
    tokio::time::timeout(DRIVER_TIMEOUT, postlude::run_completion_postlude(ctx, state)).await.unwrap();
}

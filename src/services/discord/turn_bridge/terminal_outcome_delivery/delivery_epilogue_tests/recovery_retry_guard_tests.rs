//! Host guard on the auto-retry reset: the session-died recovery handler, and a resume
//! failure driven through terminal delivery and the completion postlude.

use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) use super::super::recovery_retry_guard_test_support::assert_completed_summary;
pub(crate) use super::super::recovery_retry_guard_test_support::{
    assert_body_and_summary, resumable_session,
};
use super::*;
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, record, wire};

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

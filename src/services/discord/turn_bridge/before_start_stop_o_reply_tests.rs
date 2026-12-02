//! Where O owns the destination body a sealed before-start stop shows as a reply to the turn's
//! message: only a send that returned a real message id acks the receipt, then the close settles.
use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
use crate::services::discord::recovery_engine::o_cut_recorder;
use crate::services::discord::shared_state::test_rest;
use crate::services::tui_o::cutover::test_override::force_channels;
use std::sync::atomic::AtomicBool;

fn dead_http() -> Arc<serenity::Http> {
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let http = serenity::HttpBuilder::new("test-token").proxy(format!("http://{address}"));
    Arc::new(http.ratelimiter_disabled(true).build())
}

/// A reply shown whose receipt ack then failed is not shown again: the next attempt gets the same
/// message back from the outbound dedupe and only acks it.
#[tokio::test(flavor = "current_thread")]
async fn coldstop_o_reply_shown_before_a_failed_ack_is_acked_without_a_second_send() {
    let close = Close::open(929, |row| row.runtime_kind = Some(ClaudeTui)).await;
    let _o = force_channels(&[(929, ClaudeTui)]);
    let polled = AtomicBool::new(false);
    {
        let _rest = test_rest::install(dead_http());
        assert!(!close.consume(recorded(&polled)).await, "a refused reply");
    }
    assert_eq!(close.receipt_pending(), Some(true));
    let discord = o_cut_recorder::start(929).await;
    let _rest = test_rest::install(discord.http.clone());
    InflightTurnState::arm_before_start_receipt_fault(929, false);
    assert!(!close.consume(recorded(&polled)).await, "the ack failed");
    assert!(InflightTurnState::before_start_receipt_faults_consumed(929));
    assert_eq!(close.receipt_pending(), Some(true), "no ack yet");
    assert_eq!(discord.calls().len(), 1, "{:?}", discord.calls());
    let shown = discord.calls()[0].clone();
    let row = close.durable().unwrap();
    let again = send_stop_reply(&discord.http, &close.shared, &row).await;
    let first = Some(MessageId::new(900_001));
    assert_eq!(again, Ok(first), "the same message, not a new one");
    assert!(
        close.consume(recorded(&polled)).await,
        "{:?}",
        discord.calls()
    );
    assert!(close.durable().is_none(), "the acked close settled");
    let calls = discord.calls();
    assert_eq!(calls.len(), 1, "one reply in all: {calls:?}");
    assert_eq!(calls[0].reply_to, shown.reply_to);
    assert!(!polled.load(Ordering::Acquire), "O's body is never edited");
}

/// A turn-mode turn shows no anchor, so its stop is a reply to the user's own message; the reply
/// id acks the receipt and the close settles without any edit.
#[tokio::test(flavor = "current_thread")]
async fn coldstop_turn_mode_anchorless_turn_replies_to_the_user_message_then_settles() {
    let close = Close::open(930, |row| {
        row.runtime_kind = Some(ClaudeTui);
        row.current_msg_id = 0;
        row.anchorless_turn_mode = true;
    })
    .await;
    let _o = force_channels(&[(930, ClaudeTui)]);
    let discord = o_cut_recorder::start(930).await;
    let _rest = test_rest::install(discord.http.clone());
    let submitted = test_hooks::submitted();
    let polled = AtomicBool::new(false);
    assert!(
        close.consume(recorded(&polled)).await,
        "{:?}",
        discord.calls()
    );
    assert!(!polled.load(Ordering::Acquire), "no anchor is edited");
    assert_eq!(test_hooks::submitted(), submitted + 1);
    assert!(close.durable().is_none(), "the close cleared its row");
    let calls = discord.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].route.starts_with("POST "), "{calls:?}");
    assert_eq!(calls[0].content.as_deref(), Some(ADMITTED_ABORT_NOTICE));
    assert_eq!(
        calls[0].reply_to,
        Some(close.row.user_msg_id.to_string()),
        "a reply to the user's message"
    );
}

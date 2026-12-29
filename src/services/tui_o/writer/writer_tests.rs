#![cfg(unix)]

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Utc;

use super::confirm::{self, Verdict};
use super::deliver::{self, ChannelWriter, Step};
use super::pieces::{self, Derived, PieceWork, UnitDeriver};
use super::test_support::*;
use super::*;
use crate::services::tui_o::shadow::{CapturedRecord, ShadowProvider, UnitKey, UnitKind};
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::store::ledger::{LedgerEntry, LocalRetryMark, PieceOutcome};

#[tokio::test(start_paused = true)]
async fn a_piece_is_prepared_under_ownership_then_posted_once() {
    let harness = Harness::new();
    let epoch = harness.gate.acquired();
    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&piece("m1", "hello")).await, Step::Done);
    assert_eq!(writer.deliver(&piece("m1", "hello")).await, Step::Done);
    assert_eq!(harness.port.posts(), ["hello"]);
    assert_eq!(*harness.port.prepared_before_post.lock().unwrap(), [true]);
    let ledger = writer.store().ledger();
    assert_eq!(
        (ledger.anchor(), ledger.piece(0).map(|piece| piece.epoch)),
        (1000, Some(epoch))
    );
    assert_eq!(outcome(&mut writer, "m1"), Some(PieceOutcome::Posted(1000)));
    assert_eq!(harness.lease.released.load(Ordering::SeqCst), 1);
    assert_eq!(harness.alarms.taken(), []);
}

#[tokio::test(start_paused = true)]
async fn settlement_ignores_empty_bot_messages_when_matching_payload() {
    use crate::test_support::wait::await_within;

    const PAYLOAD: &str = "-# 아래에 응답이 이어집니다.";
    let port = FakePort::default();
    let seconds = std::time::Duration::from_secs;
    assert_eq!(port.settlement_look_delays(), (seconds(10), seconds(30)));
    let cap = confirm::LAST_LOOK + confirm::READ_TIMEOUT;
    let settle = || await_within(confirm::settle(&port, CHANNEL, 0, PAYLOAD, false, &[]), cap);

    port.say(BOT, "");
    let start = tokio::time::Instant::now();
    assert_eq!(settle().await, (Verdict::NotFound, false));
    assert_eq!(start.elapsed(), seconds(30));
    let fallback = port.say(BOT, "different text");
    assert!(matches!(settle().await, (Verdict::Unresolved(_), true)));
    let is_attributed_fallback = |message: &SeenMessage| message.id == fallback.id;
    let filtered = confirm::settle_filtered(
        &port,
        CHANNEL,
        0,
        PAYLOAD,
        false,
        &[],
        is_attributed_fallback,
    );
    assert_eq!(
        await_within(filtered, cap).await,
        (Verdict::NotFound, false)
    );
    let posted = port.say(BOT, PAYLOAD);
    let start = tokio::time::Instant::now();
    assert_eq!(settle().await, (Verdict::Posted(posted.id), false));
    assert_eq!(start.elapsed(), seconds(10));
}

struct SlowPages;

impl DiscordPort for SlowPages {
    fn bot_id(&self) -> u64 {
        BOT
    }

    fn post(&self, _: u64, _: String) -> impl Future<Output = PostOutcome> + Send + 'static {
        std::future::pending()
    }

    async fn history_after(&self, _: u64, after: u64) -> Result<Vec<SeenMessage>, String> {
        let just_inside = confirm::READ_TIMEOUT - std::time::Duration::from_millis(100);
        tokio::time::sleep(just_inside).await;
        let chatter = |n| SeenMessage {
            id: after + n,
            author_id: 7,
            content: "chatter".into(),
        };
        Ok((1..=confirm::HISTORY_PAGE as u64).map(chatter).collect())
    }

    async fn message(&self, _: u64, _: u64) -> Result<Option<SeenMessage>, String> {
        Ok(None)
    }
}

fn interrupted_posts(earlier: &str, current: &str) -> Harness {
    interrupted_last(earlier, current, unit("c1"), None)
}

fn interrupted_last(
    earlier: &str,
    current: &str,
    key: UnitKey,
    mark: Option<LocalRetryMark>,
) -> Harness {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut channel = harness.channel();
    for (serial, unit_key, payload, local_retry) in
        [(0, unit("c0"), earlier, None), (1, key, current, mark)]
    {
        let anchor_id = channel.ledger().anchor();
        let prepared = LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            summary: None,
            notice_origin: None,
            nonce: None,
            local_retry,
            serial,
            unit_key,
            piece_index: 0,
            payload: payload.to_owned(),
            anchor_id,
            epoch: 1,
        };
        channel.append_ledger(prepared).unwrap();
        if serial == 0 {
            channel
                .append_ledger(LedgerEntry::NotFound { serial })
                .unwrap();
        }
    }
    harness
}

#[tokio::test(start_paused = true)]
async fn i9743_history_recovers_trimmed_piece_after_lost_response() {
    let harness = interrupted_posts("never sent", "  was sent\n");
    harness.port.say(BOT, "was sent");
    let mut writer = harness.writer();
    writer.settle_open().await.unwrap();
    assert_eq!(outcome(&mut writer, "c1"), Some(PieceOutcome::Posted(1000)));
}

#[tokio::test(start_paused = true)]
async fn i9743_history_cannot_assign_echo_shared_with_an_earlier_piece() {
    let harness = interrupted_posts("  was sent\n", "was sent");
    harness.port.say(BOT, "was sent");
    let mut writer = harness.writer();
    writer.settle_open().await.unwrap();
    assert_eq!(
        outcome(&mut writer, "c1"),
        Some(PieceOutcome::Ambiguous(vec![1000].into()))
    );
}

#[tokio::test(start_paused = true)]
async fn a_prepared_left_by_a_crash_is_settled_before_the_next_post() {
    let harness = interrupted_posts("never sent", "was sent");
    harness.port.say(BOT, "was sent");
    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&piece("m1", "next")).await, Step::Done);
    assert_eq!(outcome(&mut writer, "c1"), Some(PieceOutcome::Posted(1000)));
    assert_eq!(outcome(&mut writer, "m1"), Some(PieceOutcome::Posted(1001)));
    assert_eq!(harness.port.posts(), ["next"]);
}

#[tokio::test(start_paused = true)]
async fn restart_during_footer_post_delivers_the_footer_and_next_reply_once() {
    let h = Harness::new();
    h.gate.acquired();
    let mut writer = h.writer();
    assert_eq!(writer.deliver(&piece("first", "answer")).await, Step::Done);
    let sent = h.port.enforced_nonces.get_or_init(Default::default);
    let mut footer = piece("first#turn_end", "summary");
    let Derived::Piece(work) = &mut footer else {
        unreachable!()
    };
    work.unit_key.kind = UnitKind::Tool;
    h.port.replies.lock().unwrap().push_back(Reply::Unsent);
    assert!(futures::poll!(Box::pin(writer.deliver(&footer))).is_pending());
    drop(writer);
    h.port.say(BOT + 1, "next input");
    let start = tokio::time::Instant::now();
    let mut recovered = h.writer();
    assert_eq!(recovered.deliver(&piece("next", "reply")).await, Step::Done);
    assert!(start.elapsed() < confirm::FIRST_LOOK);
    let sent = sent.lock().unwrap();
    assert!(sent[0].is_some() && sent[0] == sent[1]);
    let history = h.port.history.lock().unwrap();
    let visible: Vec<_> = history
        .iter()
        .filter(|msg| msg.author_id == BOT)
        .map(|msg| msg.content.as_str())
        .collect();
    assert_eq!(visible, ["answer", "summary", "reply"]);
}

#[tokio::test(start_paused = true)]
async fn thinking_refusal_does_not_block_the_next_reply() {
    for provider in [ShadowProvider::Claude, ShadowProvider::Codex] {
        let h = Harness::new();
        h.gate.acquired();
        let mut writer = h.writer();
        let mut thought = piece("thinking", "-# 💭 생각\nfirst");
        let Derived::Piece(first) = &mut thought else {
            unreachable!()
        };
        first.unit_key.provider = provider;
        assert_eq!(writer.deliver(&thought).await, Step::Done);
        let Derived::Piece(next) = &mut thought else {
            unreachable!()
        };
        next.index = 1;
        next.payload = "continued".into();
        h.port
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::Refused(403));
        assert_eq!(writer.deliver(&thought).await, Step::Done);
        drop(writer);
        let mut writer = h.writer();
        assert_eq!(writer.deliver(&thought).await, Step::Done);
        assert_eq!(writer.deliver(&piece("reply", "answer")).await, Step::Done);
        assert_eq!(h.port.posts(), ["-# 💭 생각\nfirst", "continued", "answer"]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_thought_found_on_restart_does_not_hide_the_missing_reply() {
    let h = Harness::new();
    h.gate.acquired();
    let mut writer = h.writer();
    let thought = piece("thinking", "-# 💭 생각\nprogress");
    h.port
        .replies
        .lock()
        .unwrap()
        .extend([Reply::CreatedUnseen, Reply::Unsent]);
    assert!(futures::poll!(Box::pin(writer.deliver(&thought))).is_pending());
    drop(writer);
    let mut writer = h.writer();
    let start = tokio::time::Instant::now();
    writer.settle_open().await.unwrap();
    assert!(start.elapsed() < confirm::FIRST_LOOK);
    assert_eq!(writer.deliver(&piece("reply", "answer")).await, Step::Done);
    assert_eq!(outcome(&mut writer, "reply"), Some(PieceOutcome::NotFound));
    assert_eq!(h.port.posts(), ["-# 💭 생각\nprogress", "answer"]);
}

#[tokio::test(start_paused = true)]
async fn restart_misses_a_prepared_tool_line_without_reading_history_or_delaying_the_reply() {
    let key = UnitKey {
        kind: UnitKind::Tool,
        ..unit("tool:0#card")
    };
    let harness = interrupted_last("earlier", "tool status", key, Some(LocalRetryMark::Budget));
    harness.port.say(BOT, "unrelated bot text");
    let start = tokio::time::Instant::now();
    for _ in 0..2 {
        let mut writer = harness.writer();
        assert_eq!(writer.deliver(&piece("reply", "answer")).await, Step::Done);
        let ledger = writer.store().ledger();
        assert!(
            matches!(&ledger.piece(1).unwrap().outcome, Some(PieceOutcome::Unresolved(reason)) if reason.as_str() == "tool line missed at restart without message ID")
        );
        assert!(ledger.unresolved().is_none() && !ledger.awaits_send(1));
    }
    assert_eq!(harness.port.posts(), ["answer"]);
    assert!(start.elapsed().is_zero());
    assert_eq!(harness.port.history_reads.load(Ordering::SeqCst), 0);
    assert_eq!(harness.port.message_reads.load(Ordering::SeqCst), 0);
    assert!(harness.alarms.taken().is_empty());
}

#[tokio::test(start_paused = true)]
async fn restart_still_waits_and_alarms_for_an_unconfirmed_reply_body() {
    let harness = interrupted_posts("earlier", "missing reply");
    harness.port.say(BOT, "unrelated bot text");
    let start = tokio::time::Instant::now();
    let mut writer = harness.writer();
    assert_eq!(
        writer.deliver(&piece("next", "next answer")).await,
        Step::Done
    );
    let reason = "same-author non-exact message observed";
    assert_eq!(
        outcome(&mut writer, "c1"),
        Some(PieceOutcome::Unresolved(Box::new(reason.into())))
    );
    assert!(matches!(
        harness.alarms.taken().as_slice(),
        [WriterAlarm::Unresolved {serial: 1, reason: observed, ..}] if observed == reason
    ));
    assert_eq!(start.elapsed(), confirm::LAST_LOOK);
    assert_eq!(harness.port.history_reads.load(Ordering::SeqCst), 2);
    assert_eq!(harness.port.posts(), ["next answer"]);
}

#[tokio::test(start_paused = true)]
async fn a_live_tool_post_keeps_its_strict_confirmation_without_an_answer_alarm() {
    let harness = Harness::new();
    harness.gate.acquired();
    harness.port.say(BOT, "unrelated bot text");
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);
    let Derived::Piece(mut tool) = piece("tool:0#card", "tool status") else {
        unreachable!()
    };
    tool.unit_key.kind = UnitKind::Tool;
    let start = tokio::time::Instant::now();
    let mut writer = harness.writer();
    let tool = Derived::Piece(tool);
    let (release, hold) = tokio::sync::oneshot::channel();
    harness.port.lazy.store(true, Ordering::SeqCst);
    *harness.port.hold.lock().unwrap() = Some(hold);
    let mut sending = Box::pin(writer.deliver(&tool));
    assert!(futures::poll!(&mut sending).is_pending());
    drop(sending);
    release.send(()).unwrap();
    writer.settle_open().await.unwrap();
    assert!(matches!(
        &writer.store().ledger().piece(0).unwrap().outcome,
        Some(PieceOutcome::Unresolved(reason)) if reason.as_str() == "same-author non-exact message observed"
    ));
    assert_eq!(start.elapsed(), confirm::LAST_LOOK);
    assert_eq!(harness.port.history_reads.load(Ordering::SeqCst), 2);
    assert!(harness.alarms.taken().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_restarted_writer_recovers_the_newest_post_from_its_ledger() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&piece("m1", "hello")).await, Step::Done);
    let Some(PieceOutcome::Posted(posted)) = outcome(&mut writer, "m1") else {
        panic!("piece not posted");
    };
    drop(writer);
    let _restart = deliver::forget_posted_for_tests(CHANNEL);
    let _restarted = harness.writer();
    assert!(deliver::last_posted(CHANNEL) >= Some(posted));
}

#[path = "tool_card_replay_tests.rs"]
mod tool_card_replay;

#[path = "actor_tests.rs"]
pub(crate) mod actor;
#[path = "tool_result_tests.rs"]
mod tool_result_tests;

#[path = "boundary_pending_health_tests.rs"]
mod boundary_pending_health_tests;

#[path = "turn_summary_replay_tests.rs"]
mod turn_summary_replay;

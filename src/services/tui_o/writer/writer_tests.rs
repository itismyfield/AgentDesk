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
async fn post_count_is_shared_across_threads_until_request_finishes() {
    use crate::test_support::wait::{WAIT_CAP, join_within, recv_within};

    let harness = Harness::new();
    let other = Harness::new();
    assert_eq!(harness.channel_id, other.channel_id);
    let other_writer = other.writer();
    harness.gate.acquired();
    let mut writer = harness.writer();
    assert_eq!(writer.posts_in_flight(), Some(0));
    assert_eq!(other_writer.posts_in_flight(), Some(0));
    harness.port.lazy.store(true, Ordering::SeqCst);
    let (release, hold) = tokio::sync::oneshot::channel();
    *harness.port.hold.lock().unwrap() = Some(hold);
    let item = piece("shared", "held");
    let (observed, started) = std::sync::mpsc::channel();
    let (finished, done) = std::sync::mpsc::channel();
    let observer = {
        let mut sending = std::pin::pin!(writer.deliver(&item));
        assert!(futures::poll!(&mut sending).is_pending());
        assert_eq!(*harness.port.started.lock().unwrap(), ["http"]);
        let replacement = harness.writer();
        let observer = std::thread::spawn(move || {
            let counts = || {
                (
                    replacement.posts_in_flight(),
                    other_writer.posts_in_flight(),
                )
            };
            observed.send(counts()).unwrap();
            recv_within(&done, WAIT_CAP);
            counts()
        });
        assert_eq!(recv_within(&started, WAIT_CAP), (Some(1), Some(0)));
        release.send(()).unwrap();
        assert_eq!(sending.await, Step::Done);
        observer
    };
    finished.send(()).unwrap();
    assert_eq!(join_within(observer, WAIT_CAP), (Some(0), Some(0)));
    assert_eq!(harness.port.posts(), ["held"]);
    assert_eq!(*harness.port.prepared_before_post.lock().unwrap(), [true]);
    assert_eq!(
        writer.store().ledger().piece(0).unwrap().outcome,
        Some(PieceOutcome::Posted(1000))
    );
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
        Some(PieceOutcome::Ambiguous(vec![1000]))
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
            matches!(&ledger.piece(1).unwrap().outcome, Some(PieceOutcome::Unresolved(reason)) if reason == "tool line missed at restart without message ID")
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
        Some(PieceOutcome::Unresolved(reason.into()))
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
        Some(PieceOutcome::Unresolved(reason)) if reason == "same-author non-exact message observed"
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

#[tokio::test(start_paused = true)]
async fn source_proof_budget_carries_across_retries_but_excludes_lease_wait() {
    use super::resume::ProofBudget;
    use adk_failure_policy::Alarm;
    use std::time::Duration;
    use tokio::time::Instant;

    let mut budget = ProofBudget::default();
    assert_eq!(
        budget
            .wait(tokio::time::sleep(Duration::from_secs(300)), |alarm| {
                panic!("unexpected alarm: {alarm:?}");
            })
            .await,
        Some(())
    );
    tokio::time::sleep(Duration::from_secs(901)).await;

    let since = Instant::now();
    let mut alarms = Vec::new();
    let result = budget
        .wait(std::future::pending::<()>(), |alarm| alarms.push(alarm))
        .await;
    assert_eq!(result, None);
    assert_eq!(since.elapsed(), Duration::from_secs(600));
    assert_eq!(alarms, [Alarm::RetryCapReached]);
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

#[test]
fn unsettled_projection_tracks_retirement_replacement_and_recovery() {
    use crate::services::tui_o::store::rotation::{
        BOUNDARY_FILE, Rotation, Successor, UnsettledCache,
    };
    use crate::services::tui_o::store::spool::source_key;

    const COUNT: usize = 500;
    let harness = Harness::new();
    let dir = harness
        ._runtime
        .path()
        .join("o_store")
        .join(CHANNEL.to_string());
    let boundary = dir.join(BOUNDARY_FILE);
    let source = |n: usize| SourceId {
        session_id: format!("source-{n:03}"),
        path: harness._runtime.path().join(format!("source-{n:03}.jsonl")),
        dev: 1,
        ino: n as u64 + 1,
    };
    let mut store = harness.channel();
    let mut rotation = Rotation::default();
    for n in 0..COUNT {
        let old = source(n);
        store.attach_source(&old).unwrap();
        rotation.successors.insert(
            source_key(&old),
            Successor {
                seq: Some(n as u64 + 1),
                ..Successor::from(source(n + 1))
            },
        );
    }
    store.set_retired(&source(1), true).unwrap();
    store.write_rotation(&rotation).unwrap();
    let mut cache = UnsettledCache::default();
    let mut check = |phase, store: &crate::services::tui_o::store::ChannelStore, value| {
        assert_eq!(store.unsettled_rotation(&mut cache).ok(), value, "{phase}");
    };

    check("first", &store, Some(COUNT - 1));
    check("unchanged", &store, Some(COUNT - 1));
    store.set_retired(&source(0), true).unwrap();
    check("retirement", &store, Some(COUNT - 2));
    check("retired unchanged", &store, Some(COUNT - 2));

    let original_bytes = std::fs::read(&boundary).unwrap();
    let hop = rotation.successors.remove(&source_key(&source(1))).unwrap();
    rotation
        .successors
        .insert(source_key(&source(COUNT + 1)), hop);
    let previous = std::fs::metadata(&boundary).unwrap();
    let replaced = dir.join("boundary.test-replacement");
    let replacement = serde_json::to_vec(&rotation).unwrap();
    assert_eq!(replacement.len() as u64, previous.len());
    std::fs::write(&replaced, &replacement).unwrap();
    let original_mtime = filetime::FileTime::from_last_modification_time(&previous);
    filetime::set_file_mtime(&replaced, original_mtime).unwrap();
    std::fs::rename(&replaced, &boundary).unwrap();
    check("equal-size atomic replacement", &store, Some(COUNT - 1));
    check("replacement unchanged", &store, Some(COUNT - 1));

    let intent = dir.join("source_refresh");
    std::fs::write(&intent, b"pending").unwrap();
    check("pending publication", &store, None);
    check("pending retry", &store, None);
    std::fs::remove_file(&intent).unwrap();
    check("publication resolved", &store, Some(COUNT - 1));

    std::fs::rename(&boundary, &replaced).unwrap();
    std::fs::create_dir(&boundary).unwrap();
    check("wrong file type", &store, None);
    std::fs::remove_dir(&boundary).unwrap();
    std::fs::rename(&replaced, &boundary).unwrap();
    check("file restored", &store, Some(COUNT - 1));

    std::fs::write(&boundary, original_bytes).unwrap();
    filetime::set_file_mtime(&boundary, original_mtime).unwrap();
    check("equal-size in-place replacement", &store, Some(COUNT - 2));
    check("in-place replacement unchanged", &store, Some(COUNT - 2));

    let mut broken = replacement.clone();
    broken[0] = b'!';
    std::fs::write(&boundary, broken).unwrap();
    filetime::set_file_mtime(&boundary, original_mtime).unwrap();
    check("equal-size unreadable rewrite", &store, None);
    check("unreadable retry", &store, None);
    std::fs::write(&boundary, replacement).unwrap();
    check("repaired", &store, Some(COUNT - 1));
    check("repair unchanged", &store, Some(COUNT - 1));
}

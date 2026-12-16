#![cfg(unix)]

use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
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
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};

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
    assert_eq!(settle().await, Verdict::NotFound);
    assert_eq!(start.elapsed(), seconds(30));
    let fallback = port.say(BOT, "different text");
    assert!(matches!(settle().await, Verdict::Unresolved(_)));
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
    assert_eq!(await_within(filtered, cap).await, Verdict::NotFound);
    let posted = port.say(BOT, PAYLOAD);
    let start = tokio::time::Instant::now();
    assert_eq!(settle().await, Verdict::Posted(posted.id));
    assert_eq!(start.elapsed(), seconds(10));
}

/// Answers every history read with a full page of chatter just inside the read timeout.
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

#[tokio::test(start_paused = true)]
async fn a_prepared_left_by_a_crash_is_settled_before_the_next_post() {
    let harness = Harness::new();
    harness.gate.acquired();
    let mut channel = harness.channel();
    for (serial, payload) in [(0, "never sent"), (1, "was sent")] {
        let (unit_key, payload) = (unit(&format!("c{serial}")), payload.to_string());
        let anchor_id = channel.ledger().anchor();
        let prepared = LedgerEntry::Prepared {
            tool_card_members: Vec::new(),
            reply_to: None,
            notice_origin: None,
            local_retry: None,
            serial,
            unit_key,
            piece_index: 0,
            payload,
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
    harness.port.say(BOT, "was sent");
    let mut writer = harness.writer();
    assert_eq!(writer.deliver(&piece("m1", "next")).await, Step::Done);
    assert_eq!(outcome(&mut writer, "c1"), Some(PieceOutcome::Posted(1000)));
    assert_eq!(outcome(&mut writer, "m1"), Some(PieceOutcome::Posted(1001)));
    assert_eq!(harness.port.posts(), ["next"]);
}

/// A writer opened after a restart learns O's newest post from the recovered ledger.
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
#[path = "codex_launch_cause_tests.rs"]
mod codex_launch_cause;

#[path = "turn_summary_replay_tests.rs"]
mod turn_summary_replay;

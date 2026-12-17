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

#[test]
fn unsettled_projection_recounts_only_when_its_inputs_change_or_are_unreadable() {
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
    assert_eq!(store.cursors().count(), COUNT);
    assert_eq!(store.rotation().unwrap().successors.len(), COUNT);
    let started = std::time::Instant::now();
    let baseline_rotation = store.rotation().unwrap();
    let retired: std::collections::HashSet<String> = store
        .cursors()
        .filter(|cursor| cursor.retired)
        .map(|cursor| source_key(&cursor.source))
        .collect();
    let baseline_count = baseline_rotation
        .successors
        .keys()
        .filter(|key| !retired.contains(*key))
        .count();
    let baseline_elapsed = started.elapsed();
    assert_eq!(baseline_count, COUNT - 1);
    println!(
        "UNSETTLED phase=legacy reads=1 counts=1 elapsed_us={}",
        baseline_elapsed.as_micros()
    );
    let mut cache = UnsettledCache::default();
    let mut check =
        |phase, store: &crate::services::tui_o::store::ChannelStore, value, reads, counts| {
            let before = (cache.full_reads, cache.full_counts);
            let started = std::time::Instant::now();
            let actual = store.unsettled_rotation(&mut cache).ok();
            let elapsed = started.elapsed();
            let delta = (cache.full_reads - before.0, cache.full_counts - before.1);
            println!(
                "UNSETTLED phase={phase} reads={} counts={} elapsed_us={}",
                delta.0,
                delta.1,
                elapsed.as_micros()
            );
            assert_eq!((actual, delta), (value, (reads, counts)), "{phase}");
        };

    check("first", &store, Some(COUNT - 1), 1, 1);
    for _ in 0..16 {
        check("unchanged", &store, Some(COUNT - 1), 0, 0);
    }
    store.set_retired(&source(0), true).unwrap();
    check("retirement", &store, Some(COUNT - 2), 1, 1);
    check("retired unchanged", &store, Some(COUNT - 2), 0, 0);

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
    check(
        "equal-size atomic replacement",
        &store,
        Some(COUNT - 1),
        1,
        1,
    );
    check("replacement unchanged", &store, Some(COUNT - 1), 0, 0);

    let intent = dir.join("source_refresh");
    std::fs::write(&intent, b"pending").unwrap();
    check("pending publication", &store, None, 0, 0);
    check("pending retry", &store, None, 0, 0);
    std::fs::remove_file(&intent).unwrap();
    check("publication resolved", &store, Some(COUNT - 1), 1, 1);

    std::fs::rename(&boundary, &replaced).unwrap();
    std::fs::create_dir(&boundary).unwrap();
    check("wrong file type", &store, None, 0, 0);
    std::fs::remove_dir(&boundary).unwrap();
    std::fs::rename(&replaced, &boundary).unwrap();
    check("file restored", &store, Some(COUNT - 1), 1, 1);

    std::fs::write(&boundary, original_bytes).unwrap();
    filetime::set_file_mtime(&boundary, original_mtime).unwrap();
    check(
        "equal-size in-place replacement",
        &store,
        Some(COUNT - 2),
        1,
        1,
    );
    check(
        "in-place replacement unchanged",
        &store,
        Some(COUNT - 2),
        0,
        0,
    );

    let mut broken = replacement.clone();
    broken[0] = b'!';
    std::fs::write(&boundary, broken).unwrap();
    filetime::set_file_mtime(&boundary, original_mtime).unwrap();
    check("equal-size unreadable rewrite", &store, None, 1, 0);
    check("unreadable retry", &store, None, 1, 0);
    std::fs::write(&boundary, replacement).unwrap();
    check("repaired", &store, Some(COUNT - 1), 1, 1);
    check("repair unchanged", &store, Some(COUNT - 1), 0, 0);
}

//! What a Herdr-configured channel's actor publishes that it still owes, and the POSTs its writers
//! count as running, both as a drain of the channel's home reads them.

use std::time::Duration;

use super::super::super::actor::{
    Demand, Owing, Undelivered, spawn_projecting, undelivered_reads_for_test,
};
use super::super::super::deliver::{POST_TIMEOUT, posts_in_flight};
use super::*;
use crate::services::tui_o::store::rotation::BOUNDARY_FILE;

fn herdr_configured() -> crate::config::session_hosts::ForcedSessionHosts {
    crate::config::session_hosts::force_for_test(Some("mac-mini"), &[(CHANNEL, "mac-mini")])
}

/// What a poll publishes for the single read each test makes, stamped with that read's number.
fn owes(owed: usize, prepared: usize, uncaptured: usize, binding_pending: usize) -> Undelivered {
    Undelivered {
        owed,
        prepared,
        unsealed: 0,
        uncaptured,
        binding_pending,
        asked: 1,
        ..Undelivered::default()
    }
}

/// The counts the actor published, without its per-source capture positions.
fn counts(owed: &watch::Receiver<Option<Undelivered>>) -> Option<Undelivered> {
    owed.borrow().clone().map(|owed| Undelivered {
        captured: Vec::new(),
        ..owed
    })
}

/// A piece left `Prepared` by a crash, with no result recorded.
fn crashed_mid_post(harness: &Harness) {
    let mut channel = harness.channel();
    let anchor_id = channel.ledger().anchor();
    let prepared = LedgerEntry::Prepared {
        reply_to: None,
        notice_origin: None,
        local_retry: None,
        serial: 0,
        unit_key: unit("c0"),
        piece_index: 0,
        payload: "maybe sent".into(),
        anchor_id,
        epoch: 1,
    };
    channel.append_ledger(prepared).unwrap();
}

/// Runs the actor publishing what it owes while its demand is wanted; the stop sender ends it.
fn spawn_owing(
    writer: Writer,
    bindings: Arc<FakeBindings>,
    provider: ShadowProvider,
) -> (
    watch::Sender<bool>,
    Actor,
    watch::Receiver<Option<Undelivered>>,
    Demand,
) {
    let (stop, stopped) = watch::channel(false);
    let owing = Owing::default();
    let (owed, demand) = (owing.published.subscribe(), owing.demand.clone());
    let watches = (
        stopped,
        watch::channel(false).0,
        watch::channel(None).0,
        owing,
    );
    let config = WriterConfig {
        enabled: true,
        ..Default::default()
    };
    let task = spawn_projecting(&config, None, writer, provider, bindings, watches);
    (stop, task.expect("enabled"), owed, demand)
}

// Each kind of responsibility the drain waits on shows in the published projection while it
// lasts and clears once delivered; an unreadable store publishes no answer rather than zero.
#[tokio::test(start_paused = true)]
async fn the_actor_publishes_each_undelivered_responsibility_until_it_clears() {
    let (harness, path, a) = switched_over(&row("m0", "before"));
    let _hosts = herdr_configured();
    crashed_mid_post(&harness);
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    let claude = ShadowProvider::Claude;
    let (stop, task, owed, demand) = spawn_owing(writer, Arc::clone(&bindings), claude);
    let _wanting = demand.want();
    polls(2).await;
    assert_eq!(counts(&owed), Some(owes(0, 1, 0, 0)), "an open Prepared");

    let torn = row("m2", "two");
    let (head, tail) = torn.split_at(torn.len() / 2);
    append(&path, &row("m1", "one"));
    append(&path, head);
    let pending = BindingTarget::Pending {
        payload_session_id: "s2".into(),
        payload_transcript_path: path.with_file_name("s2.jsonl"),
    };
    bindings.commit(bound(2, Some(&a), pending, BindingCause::Clear, None));
    polls(2).await;
    assert_eq!(
        counts(&owed),
        Some(owes(2, 1, 1, 1)),
        "without ownership the piece, the torn line and the pending bind all wait"
    );

    // The open Prepared is settled from history first, after its last look.
    harness.gate.acquired();
    polls(35).await;
    assert_eq!(harness.port.posts(), ["one"]);
    assert_eq!(counts(&owed), Some(owes(0, 0, 1, 1)), "posted and settled");
    append(&path, tail);
    let next = path.with_file_name("s2.jsonl");
    std::fs::write(&next, row("n1", "new")).unwrap();
    let resolved = BindingRecord::Resolved {
        resolves_seq: 2,
        source: source_id_for("s2", &next).unwrap(),
    };
    bindings.commit(event(3, resolved, Utc::now()));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["one", "two", "new"]);
    assert_eq!(counts(&owed), Some(owes(0, 0, 0, 0)), "all clear");

    let store = path.parent().unwrap().join("o_store");
    let boundary = store.join(CHANNEL.to_string()).join(BOUNDARY_FILE);
    std::fs::write(&boundary, b"{not json").unwrap();
    polls(2).await;
    assert_eq!(counts(&owed), None, "unreadable is not zero");
    halt(stop, task).await;
    assert!(owed.has_changed().is_err(), "the ended actor dropped it");
}

// A channel without Herdr keeps its POST count without enabling drain publication reads.
#[tokio::test(start_paused = true)]
async fn a_channel_without_herdr_publishes_nothing_and_counts_no_posts() {
    let (harness, path, _) = switched_over(&row("m0", "before"));
    harness.gate.acquired();
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    let (stop, task, owed, demand) = spawn_owing(writer, bindings, ShadowProvider::Claude);
    let _wanting = demand.want();
    append(&path, &row("m1", "one"));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["one"]);
    assert_eq!(counts(&owed), None);
    assert!(!owed.has_changed().unwrap(), "never published");
    assert_eq!(undelivered_reads_for_test(), 0);
    assert_eq!(posts_in_flight(CHANNEL), Some(0));
    halt(stop, task).await;
}

// An announced unit whose sealing record has not come yet is owed until that record arrives.
#[tokio::test(start_paused = true)]
async fn an_announced_unit_counts_as_unsealed_until_its_record_seals_it() {
    let codex = |value: serde_json::Value| {
        let mut line = serde_json::to_vec(&value).unwrap();
        line.push(b'\n');
        line
    };
    let (harness, path, _) = switched_over(b"");
    let _hosts = herdr_configured();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    let (stop, task, owed, demand) = spawn_owing(writer, bindings, ShadowProvider::Codex);
    let _wanting = demand.want();
    let announced = serde_json::json!({"type": "event_msg", "payload": {
        "type": "item_completed", "item": {"type": "AgentMessage", "id": "msg_c1"}}});
    append(&path, &codex(announced));
    polls(3).await;
    let unsealed = Undelivered {
        unsealed: 1,
        ..owes(0, 0, 0, 0)
    };
    assert_eq!(counts(&owed), Some(unsealed));
    let sealed = serde_json::json!({"type": "response_item", "payload": {
        "type": "message", "role": "assistant", "id": "msg_c1",
        "content": [{"type": "output_text", "text": "hello"}]}});
    append(&path, &codex(sealed));
    polls(3).await;
    assert_eq!(harness.port.posts(), ["hello"]);
    assert_eq!(counts(&owed), Some(owes(0, 0, 0, 0)), "sealed and posted");
    halt(stop, task).await;
}

/// One POST that waits on `hold` until it is released or dropped.
fn held_post(harness: &Harness) -> tokio::sync::oneshot::Sender<()> {
    let (release, hold) = tokio::sync::oneshot::channel();
    harness.port.lazy.store(true, Ordering::SeqCst);
    *harness.port.hold.lock().unwrap() = Some(hold);
    release
}

// A POST counts from its start until its request ends, is timed out and aborted, or finishes
// after the writer that started it is gone; the channel's writers share the count.
#[tokio::test(start_paused = true)]
async fn a_post_counts_as_running_from_its_start_until_its_request_is_gone() {
    let harness = Harness::new();
    harness.gate.acquired();
    assert_eq!(posts_in_flight(CHANNEL), None, "no writer counted yet");

    let release = held_post(&harness);
    let mut writer = harness.writer();
    assert_eq!(posts_in_flight(CHANNEL), Some(0));
    let delivered = tokio::spawn(async move { writer.deliver(&piece("m1", "a")).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(posts_in_flight(CHANNEL), Some(1), "running");
    release.send(()).unwrap();
    assert_eq!(delivered.await.unwrap(), Step::Done);
    assert_eq!(posts_in_flight(CHANNEL), Some(0), "ended");

    let _never = held_post(&harness);
    let mut writer = harness.writer();
    let timed_out = tokio::spawn(async move { writer.deliver(&piece("m2", "b")).await });
    tokio::time::sleep(POST_TIMEOUT - Duration::from_secs(1)).await;
    assert_eq!(posts_in_flight(CHANNEL), Some(1));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(posts_in_flight(CHANNEL), Some(0), "aborted at the timeout");
    timed_out.await.unwrap();

    let release = held_post(&harness);
    let mut writer = harness.writer();
    let dropped = tokio::spawn(async move { writer.deliver(&piece("m3", "c")).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    dropped.abort();
    let _ = dropped.await;
    let _next = harness.writer();
    assert_eq!(posts_in_flight(CHANNEL), Some(1), "outlives its writer");
    release.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(posts_in_flight(CHANNEL), Some(0));
}

#[tokio::test(start_paused = true)]
async fn local_retry_pending_budget_is_owed_even_with_no_ordinary_work_or_open_prepared() {
    use crate::services::tui_o::store::ledger::LocalRetryMark;
    let (harness, _, _) = switched_over(b"");
    let _hosts = herdr_configured();
    harness.gate.acquired();
    let mut writer = harness.writer();
    let store = writer.store();
    store
        .append_ledger(LedgerEntry::Prepared {
            reply_to: None,
            notice_origin: None,
            serial: 0,
            unit_key: unit("root"),
            piece_index: 0,
            payload: "durable".into(),
            anchor_id: 100,
            epoch: 1,
            local_retry: Some(LocalRetryMark::Budget),
        })
        .unwrap();
    store
        .append_ledger(LedgerEntry::NotFound { serial: 0 })
        .unwrap();
    let bindings = startup_log(&mut writer);
    let (stop, task, owed, demand) = spawn_owing(writer, bindings, ShadowProvider::Claude);
    let _wanting = demand.want();
    polls(3).await;
    assert_eq!(counts(&owed), Some(owes(1, 0, 0, 0)));
    assert!(harness.port.posts().is_empty());
    halt(stop, task).await;
}

/// `startup_log` for a channel other than `CHANNEL`.
fn startup_log_on(writer: &mut Writer, channel: u64) -> Arc<FakeBindings> {
    let bindings = Arc::new(FakeBindings::new());
    let sources: Vec<SourceId> = writer.store().cursors().map(|c| c.source.clone()).collect();
    for (seq, source) in (1..).zip(sources) {
        let target = BindingTarget::Source(source);
        let mut startup = bound(seq, None, target, BindingCause::Startup, None);
        startup.channel_id = channel;
        bindings.commit(startup);
    }
    bindings
}

/// A confirmed turn-mode channel's actor answers the carried-turn close only while asked,
/// with each source's real capture and the debts the close requires to be zero.
#[tokio::test(start_paused = true)]
async fn actual_actor_uncaptured_end_cannot_close_carried_turn() {
    let channel = 7_533_201;
    let _turns = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
    let (harness, path, _) = switched_over_on(channel, &row("m0", "before"));
    harness.gate.acquired();
    let mut writer = harness.writer();
    let bindings = startup_log_on(&mut writer, channel);
    let (stop, task, owed, demand) = spawn_owing(writer, bindings, ShadowProvider::Claude);
    polls(3).await;
    assert!(
        !owed.has_changed().unwrap(),
        "nobody asked, so nothing is read"
    );
    let wanting = demand.want();
    polls(2).await;
    let len = std::fs::metadata(&path).unwrap().len();
    let drained = owed.borrow().clone().expect("a turn-mode channel answers");
    assert!(drained.asked >= wanting.asked());
    assert_eq!(
        counts(&owed),
        Some(Undelivered {
            asked: drained.asked,
            ..owes(0, 0, 0, 0)
        })
    );
    assert_eq!(
        drained.captured,
        vec![(path.clone(), len)],
        "captured through the end"
    );

    // The last reply and its end land before the actor's next poll: the published capture is
    // behind them, so no close can stand on it.
    append(&path, &row("m1", "last"));
    let end = std::fs::metadata(&path).unwrap().len();
    let stale = owed.borrow().clone().unwrap();
    assert!(stale.captured.iter().all(|(_, through)| *through < end));
    polls(2).await;
    let caught = owed.borrow().clone().unwrap();
    assert_eq!(caught.captured, vec![(path.clone(), end)]);
    assert_eq!(harness.port.posts(), ["last"]);

    // A line still being written is read past by the file length but not captured: the actor
    // publishes where its capture stands, never the length.
    let torn = row("m2", "torn");
    let (head, tail) = torn.split_at(torn.len() / 2);
    append(&path, head);
    polls(2).await;
    let partial = owed.borrow().clone().unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    assert_eq!(partial.uncaptured, 1, "{partial:?}");
    assert_eq!(
        partial.captured,
        vec![(path.clone(), end)],
        "short of the torn line"
    );
    assert!(end < len);
    append(&path, tail);
    polls(2).await;
    let whole = std::fs::metadata(&path).unwrap().len();
    assert_eq!(
        owed.borrow().clone().unwrap().captured,
        vec![(path.clone(), whole)]
    );
    halt(stop, task).await;
}

/// A piece captured but whose POST is still running keeps `posting`, so it is not drained.
#[tokio::test(start_paused = true)]
async fn actual_actor_captured_unposted_end_keeps_carried_turn() {
    let channel = 7_533_202;
    let _turns = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
    let (harness, path, _) = switched_over_on(channel, &row("m0", "before"));
    harness.gate.acquired();
    let release = held_post(&harness);
    let mut writer = harness.writer();
    let bindings = startup_log_on(&mut writer, channel);
    let (stop, task, owed, demand) = spawn_owing(writer, bindings, ShadowProvider::Claude);
    let _wanting = demand.want();
    append(&path, &row("m1", "held"));
    polls(3).await;
    let held = owed.borrow().clone().unwrap();
    let end = std::fs::metadata(&path).unwrap().len();
    assert!(
        held.captured.iter().any(|(_, through)| *through == end),
        "captured"
    );
    assert!(
        held.posting + held.prepared + held.owed > 0,
        "an unfinished POST is still owed: {held:?}"
    );
    release.send(()).unwrap();
    polls(3).await;
    assert_eq!(harness.port.posts(), ["held"]);
    let done = owed.borrow().clone().unwrap();
    assert_eq!((done.posting, done.prepared, done.owed), (0, 0, 0));

    // A POST another writer of the channel is running is published on its own.
    let release = held_post(&harness);
    let mut other = harness.writer();
    let running = tokio::spawn(async move { other.deliver(&piece("m9", "other")).await });
    polls(2).await;
    let posting = owed.borrow().clone().unwrap();
    assert_eq!(posting.posting, 1, "{posting:?}");
    release.send(()).unwrap();
    running.await.unwrap();
    halt(stop, task).await;
}

/// The close's read takes only a poll that read the store after it asked: an earlier zero is
/// passed over for the debt the next poll finds.
#[tokio::test(start_paused = true)]
async fn undelivered_request_rejects_pre_request_publication() {
    let channel = 7_533_203;
    let _turns = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
    let (harness, path, _) = switched_over_on(channel, b"");
    let mut writer = harness.writer();
    let bindings = startup_log_on(&mut writer, channel);
    let (stop, task, owed, demand) = spawn_owing(writer, bindings, ShadowProvider::Claude);
    let readiness = super::super::super::host::Readiness::default();
    let view = super::super::super::host::OwedView {
        published: owed.clone(),
        demand: demand.clone(),
    };
    readiness.track_owed_for_test(channel, view);
    let first = readiness
        .undelivered_after(channel, Duration::from_secs(3))
        .await
        .expect("an answer");
    assert_eq!(first.owed, 0, "nothing owed yet");
    // Not owned: the new piece stays owed. The earlier zero is still the latest publication.
    append(&path, &row("m1", "owed"));
    assert_eq!(owed.borrow().as_ref().map(|owed| owed.owed), Some(0));
    let fresh = readiness
        .undelivered_after(channel, Duration::from_secs(3))
        .await
        .expect("an answer");
    assert!(fresh.asked > first.asked);
    assert!(
        fresh.owed > 0,
        "the poll after the ask found the piece: {fresh:?}"
    );
    halt(stop, task).await;
}

/// A bind not applied yet keeps `binding_pending`, so no capture can be read as complete.
#[tokio::test(start_paused = true)]
async fn unapplied_binding_cannot_publish_close_proof() {
    let channel = 7_533_204;
    let _turns = crate::services::tui_o::turn_mode::TestConfirmation::new(channel);
    let (harness, path, a) = switched_over_on(channel, &row("m0", "before"));
    let mut writer = harness.writer();
    let bindings = startup_log_on(&mut writer, channel);
    let (stop, task, owed, demand) =
        spawn_owing(writer, Arc::clone(&bindings), ShadowProvider::Claude);
    let _wanting = demand.want();
    let pending = BindingTarget::Pending {
        payload_session_id: "s2".into(),
        payload_transcript_path: path.with_file_name("s2.jsonl"),
    };
    let mut clear = bound(2, Some(&a), pending, BindingCause::Clear, None);
    clear.channel_id = channel;
    bindings.commit(clear);
    polls(2).await;
    let waiting = owed.borrow().clone().unwrap();
    assert!(waiting.binding_pending >= 1, "{waiting:?}");
    halt(stop, task).await;
}

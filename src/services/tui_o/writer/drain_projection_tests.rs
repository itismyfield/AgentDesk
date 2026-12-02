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

/// One POST that waits on `hold` until it is released or dropped.
fn held_post(harness: &Harness) -> tokio::sync::oneshot::Sender<()> {
    let (release, hold) = tokio::sync::oneshot::channel();
    harness.port.lazy.store(true, Ordering::SeqCst);
    *harness.port.hold.lock().unwrap() = Some(hold);
    release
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

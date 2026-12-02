use std::time::Duration;

use super::super::super::WriterConfig;
use super::super::super::actor::{Demand, Owing, Undelivered, spawn_projecting};
use super::super::super::binding::{BindingCause, BindingRecord, BindingTarget};
use super::super::super::test_support::{
    Actor, CHANNEL, FakeBindings, Harness, Writer, append, bound, event, halt, polls, row,
    startup_log, switched_over, switched_over_on, unit,
};
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, binding_reader::source_id_for};
use crate::services::tui_o::store::ledger::LedgerEntry;
use crate::services::tui_o::store::rotation::BOUNDARY_FILE;
use chrono::Utc;
use std::sync::Arc;
use tokio::sync::watch;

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

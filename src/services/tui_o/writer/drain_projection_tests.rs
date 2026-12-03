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

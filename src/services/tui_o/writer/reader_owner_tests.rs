//! Reader counting after a later execution in the same pane replaced the source's writer.

use super::*;

/// Hops through `ids`, gives each event the pane and execution nonce `run` names for its seq,
/// and reads every source to its end.
fn executions(
    harness: &Harness,
    bindings: &Arc<FakeBindings>,
    ids: &[SourceId],
    run: impl Fn(u64) -> (&'static str, String),
) {
    let body = |i: usize| row(&format!("m{i}"), "body");
    executions_with(harness, bindings, ids, run, body);
}

/// As `executions`, writing `body(i)` to source `i`.
fn executions_with(
    harness: &Harness,
    bindings: &Arc<FakeBindings>,
    ids: &[SourceId],
    run: impl Fn(u64) -> (&'static str, String),
    body: impl Fn(usize) -> Vec<u8>,
) {
    for (seq, pair) in (2..).zip(ids.windows(2)) {
        bindings.commit(hop(seq, &pair[0], &pair[1]));
    }
    for event in bindings.events.lock().unwrap().iter_mut() {
        let (pane, nonce) = run(event.seq);
        (event.tmux_session, event.execution_nonce) = (pane.into(), nonce);
    }
    for (i, source) in ids.iter().enumerate() {
        append(&source.path, &body(i));
    }
    let (mut sources, mut writer, mut deriver, _) = resume(harness, bindings.clone());
    let captured = sources.capture(&mut writer, &mut deriver, &mut VecDeque::new());
    captured.unwrap();
}

fn restarted<B: BindingEvents>(
    harness: &Harness,
    bindings: Arc<B>,
) -> (Sources<B>, HealthyWriter, UnitDeriver) {
    restarted_as(harness, bindings, ShadowProvider::Claude)
}

fn restarted_as<B: BindingEvents>(
    harness: &Harness,
    bindings: Arc<B>,
    provider: ShadowProvider,
) -> (Sources<B>, HealthyWriter, UnitDeriver) {
    let (mut writer, health, counts) = health_writer(harness);
    let mut sources = Sources::new(harness.channel_id, provider, bindings);
    let mut deriver = UnitDeriver::new(harness.channel_id, provider);
    sources
        .resume(&mut writer, &mut deriver, &mut VecDeque::new())
        .unwrap();
    sources.follow(&mut writer).unwrap();
    sources.tend(&mut writer).unwrap();
    (sources, (writer, health, counts), deriver)
}

/// The published count and alarm after a restart, with every source left unretired.
fn restart_count(run: impl Fn(u64) -> (&'static str, String)) -> (usize, bool) {
    let (harness, ids, bindings) = fixture(MAX_READERS + 2);
    executions(&harness, &bindings, &ids, run);
    let (_, (mut writer, health, counts), _) = restarted(&harness, bindings);
    let alarmed = active(&health).contains(&format!("tui_o:too_many_readers:{CHANNEL}"));
    let store = writer.store();
    assert!(ids.iter().all(|s| !store.cursor(s).unwrap().retired));
    (*counts.lock().unwrap().last().unwrap(), alarmed)
}

const LAST_HOP: u64 = MAX_READERS as u64 + 2;

#[test]
fn restart_counts_only_sources_an_unreplaced_execution_may_still_write() {
    let each_hop_new = restart_count(|seq| ("tmux", format!("execution-{seq}")));
    assert_eq!(each_hop_new, (1, false), "each hop from a new execution");
    let one_execution = restart_count(|_| ("tmux", "one".into()));
    assert_eq!(one_execution, (MAX_READERS + 2, true), "one execution");
    let other_pane = restart_count(|seq| {
        (
            if seq < LAST_HOP { "other" } else { "tmux" },
            format!("e{seq}"),
        )
    });
    assert_eq!(other_pane, (2, false), "each pane keeps its latest writer");
}

/// A log that cannot be watched, as a failed subscription leaves it.
struct Unwatched(Arc<FakeBindings>);

impl BindingEvents for Unwatched {
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        self.0.binding_events_since(channel, after)
    }

    fn subscribe(&self, _channel: u64) -> tokio::sync::watch::Receiver<u64> {
        tokio::sync::watch::channel(u64::MAX).1
    }
}

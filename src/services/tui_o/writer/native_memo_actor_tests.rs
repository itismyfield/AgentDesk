//! A publishing actor skips quiescent native offers without changing which records it posts.
use super::*;
use crate::services::tui_o::writer::actor::native_input::{
    EvidencePort, NativePort, Snapshot, spawn_native,
};
use crate::services::tui_o::writer::input_facts::native::Observation;
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::test_support::wait::{WAIT_CAP, await_within};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

type Held<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// A port with no registrations that counts the snapshots the actor asks for.
#[derive(Default)]
pub(super) struct Unregistered {
    snapshots: AtomicUsize,
    snapshot_entries: AtomicUsize,
    retry_pending: AtomicBool,
    retry_source_entries: AtomicUsize,
    retry_source: std::sync::Mutex<Option<String>>,
    fail_retry_source: AtomicBool,
    change_custody_on_recovery: AtomicBool,
    observed_sources: std::sync::Mutex<Option<Vec<(String, u64)>>>,
    offers: AtomicUsize,
    registry_revision: std::sync::atomic::AtomicU64,
    custody_revision: std::sync::atomic::AtomicU64,
    snapshot_seen: tokio::sync::Notify,
    blocked: AtomicBool,
}
impl Unregistered {
    fn registry_revisions(&self) -> [u64; 2] {
        [
            self.registry_revision.load(Ordering::SeqCst),
            self.custody_revision.load(Ordering::SeqCst),
        ]
    }
}

impl EvidencePort for Unregistered {
    fn work_stamp(&self) -> std::task::Poll<Option<u64>> {
        if self.blocked.load(Ordering::SeqCst) {
            return std::task::Poll::Pending;
        }
        std::task::Poll::Ready(Some(self.registry_revision.load(Ordering::SeqCst)))
    }

    fn retry_pending(&self) -> bool {
        self.retry_pending.load(Ordering::SeqCst)
    }

    fn quiet_revisions(&self) -> Held<'_, Option<Vec<u64>>> {
        Box::pin(async { Some(self.registry_revisions().to_vec()) })
    }

    fn snapshot(&self, _: NoticeOrigin) -> Held<'_, Result<Snapshot, String>> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        self.snapshot_seen.notify_one();
        let registry_revisions = self.registry_revisions().to_vec();
        let (generation, registrations) = (1, Vec::new());
        Box::pin(async move {
            Ok(Snapshot {
                generation,
                registrations,
                receipt_decisions: Vec::new(),
                registry_revisions,
                has_open_barrier: false,
            })
        })
    }
    fn snapshot_since<'a>(
        &'a self,
        origin: NoticeOrigin,
        known: Option<&'a [u64]>,
    ) -> Held<'a, Result<Option<Snapshot>, String>> {
        Box::pin(async move {
            self.snapshot_entries.fetch_add(1, Ordering::SeqCst);
            let source = &origin.record.source.session_id;
            if let Some(observed) = self.observed_sources.lock().unwrap().as_mut() {
                observed.push((source.clone(), self.custody_revision.load(Ordering::SeqCst)));
            }
            let selected = self
                .retry_source
                .lock()
                .unwrap()
                .as_deref()
                .unwrap_or("retry-only")
                == source.as_str();
            if selected {
                self.retry_source_entries.fetch_add(1, Ordering::SeqCst);
                if self
                    .change_custody_on_recovery
                    .swap(false, Ordering::SeqCst)
                {
                    self.fail_retry_source.store(false, Ordering::SeqCst);
                    self.retry_pending.store(false, Ordering::SeqCst);
                    self.custody_revision.fetch_add(1, Ordering::SeqCst);
                }
                if self.fail_retry_source.load(Ordering::SeqCst) {
                    return Err("retry source temporarily unavailable".into());
                }
            }
            if known == Some(self.registry_revisions().as_slice()) {
                return Ok(None);
            }
            self.snapshot(origin).await.map(Some)
        })
    }
    fn offer(
        &self,
        _: Observation,
        _: Observation,
        _: usize,
        _: NoticeOrigin,
    ) -> Held<'_, Result<bool, String>> {
        Box::pin(async { Err("nothing is registered".into()) })
    }
    fn retry(&self) -> Held<'_, ()> {
        self.offers.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {})
    }
}

fn spawn_on(harness: &Harness, port: &Arc<Unregistered>) -> (watch::Sender<bool>, Actor) {
    let mut writer = harness.writer();
    let bindings = startup_log(&mut writer);
    spawn_bound(writer, bindings, port)
}

fn spawn_bound(
    writer: Writer,
    bindings: Arc<impl BindingEvents>,
    port: &Arc<Unregistered>,
) -> (watch::Sender<bool>, Actor) {
    let (stop, stopped) = watch::channel(false);
    let config = crate::services::tui_o::writer::WriterConfig {
        enabled: true,
        producer_absent: false,
    };
    let projections = (
        stopped,
        watch::channel(false).0,
        watch::channel(None).0,
        crate::services::tui_o::writer::actor::Owing::default(),
    );
    let inner = port.clone() as Arc<dyn EvidencePort>;
    let native = Some(NativePort { inner });
    let provider = ShadowProvider::Claude;
    let task = spawn_native(
        &config,
        None,
        writer,
        provider,
        bindings,
        projections,
        native,
    );
    (stop, task.unwrap())
}

#[tokio::test(start_paused = true)]
async fn memo_hits_keep_every_post_exactly_once() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    harness.gate.acquired();
    let port = Arc::new(Unregistered::default());
    let (stop, task) = spawn_on(&harness, &port);
    append(&path, &row("m1", "first"));
    polls(6).await;
    let after_first = port.snapshots.load(Ordering::SeqCst);
    let offers = || port.offers.load(Ordering::SeqCst);
    let unchanged = offers();
    assert!(unchanged > 0);
    polls(6).await;
    assert_eq!(port.snapshots.load(Ordering::SeqCst), after_first);
    assert_eq!(
        offers(),
        unchanged,
        "skipped ticks never enter offer_native"
    );
    port.registry_revision.fetch_add(1, Ordering::SeqCst);
    crate::services::tui_o::store::wake_writer(harness.channel_id);
    polls(1).await;
    assert_eq!(
        offers(),
        unchanged + 1,
        "the changed registry wakes exactly one offer"
    );
    let after_registry_change = port.snapshots.load(Ordering::SeqCst);
    assert!(after_registry_change > after_first);
    polls(5).await;
    assert_eq!(offers(), unchanged + 1);
    await_within(port.snapshot_seen.notified(), WAIT_CAP).await;

    port.blocked.store(true, Ordering::SeqCst);
    port.registry_revision.fetch_add(1, Ordering::SeqCst);
    crate::services::tui_o::store::wake_writer(harness.channel_id);
    polls(3).await;
    assert_eq!(offers(), unchanged + 1, "no offer while the stamp is busy");

    port.blocked.store(false, Ordering::SeqCst);
    await_within(port.snapshot_seen.notified(), WAIT_CAP).await;
    assert_eq!(offers(), unchanged + 2, "the blocked wake is retained");
    let after_unblock = port.snapshots.load(Ordering::SeqCst);
    assert!(after_unblock > after_registry_change);
    polls(3).await;
    assert_eq!(offers(), unchanged + 2);
    append(&path, &row("m2", "second"));
    polls(6).await;
    assert!(port.snapshots.load(Ordering::SeqCst) > after_unblock);
    halt(stop, task).await;
    let (stop, task) = spawn_on(&harness, &port);
    append(&path, &row("m3", "third"));
    polls(6).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["first", "second", "third"]);
    assert_eq!(harness.alarms.taken(), []);
}

#[tokio::test(start_paused = true)]
async fn due_port_retries_do_not_revisit_a_quiet_source_until_inputs_change() {
    let channel = 961501;
    let (harness, path, source) = switched_over_on(channel, &row("m0", "before the switch"));
    harness.gate.acquired();
    let port = Arc::new(Unregistered::default());
    let bindings = Arc::new(FakeBindings::new());
    let mut startup = bound(
        1,
        None,
        BindingTarget::Source(source),
        BindingCause::Startup,
        None,
    );
    startup.channel_id = channel;
    bindings.commit(startup);
    let (stop, task) = spawn_bound(harness.writer(), bindings, &port);
    let retries = || port.offers.load(Ordering::SeqCst);
    let entries = || port.snapshot_entries.load(Ordering::SeqCst);
    let snapshots = || port.snapshots.load(Ordering::SeqCst);

    append(&path, &row("m1", "first"));
    polls(6).await;
    assert!(snapshots() > 0, "the initial source was observed");
    assert_eq!(harness.port.posts(), ["first"]);

    let before_retry = retries();
    let quiet_entries = entries();
    port.retry_pending.store(true, Ordering::SeqCst);
    tokio::time::sleep(super::actor::POLL_INTERVAL + std::time::Duration::from_millis(20)).await;
    assert!(retries() > before_retry, "the due port ran within one poll");
    assert_eq!(
        entries(),
        quiet_entries,
        "the quiet source was not revisited"
    );
    let after_first_retry = retries();
    polls(4).await;
    assert!(retries() > after_first_retry, "port retries continue");
    assert_eq!(entries(), quiet_entries);

    let before_registry = snapshots();
    port.registry_revision.fetch_add(1, Ordering::SeqCst);
    polls(4).await;
    assert_eq!(entries(), quiet_entries + 1);
    assert_eq!(snapshots(), before_registry + 1);

    let client_work = port.work_stamp();
    port.custody_revision.fetch_add(1, Ordering::SeqCst);
    assert_eq!(port.work_stamp(), client_work);
    polls(4).await;
    assert_eq!(entries(), quiet_entries + 2);
    assert_eq!(snapshots(), before_registry + 2);

    append(&path, &row("m2", "second"));
    polls(6).await;
    assert!(
        snapshots() > before_registry + 2,
        "transcript growth was observed"
    );
    assert_eq!(harness.port.posts(), ["first", "second"]);
    let quiet_again = entries();
    let after_growth = retries();
    polls(4).await;
    assert!(retries() > after_growth);
    assert_eq!(entries(), quiet_again);

    halt(stop, task).await;
    assert_eq!(harness.alarms.taken(), []);
}

fn spawn_source_group(
    channel: u64,
    names: &[&str],
    port: &Arc<Unregistered>,
) -> (Harness, watch::Sender<bool>, Actor) {
    use crate::services::tui_o::store::InitSource;
    use sha2::{Digest, Sha256};

    let mut sources = Vec::new();
    let harness = Harness::build_channel(channel, |runtime| {
        names
            .iter()
            .copied()
            .map(|name| {
                let path = runtime.join(format!("{name}.jsonl"));
                let body = row(name, "already delivered");
                std::fs::write(&path, &body).unwrap();
                let source = source_id_for(name, &path).unwrap();
                sources.push(source.clone());
                InitSource {
                    source_id: source,
                    delivery_start: body.len() as u64,
                    prefix_hash: hex::encode(Sha256::digest(&body)),
                }
            })
            .collect()
    });
    harness.gate.acquired();
    let bindings = Arc::new(FakeBindings::new());
    for (seq, source) in (1..).zip(sources) {
        let mut startup = bound(
            seq,
            None,
            BindingTarget::Source(source),
            BindingCause::Startup,
            None,
        );
        startup.channel_id = channel;
        bindings.commit(startup);
    }
    let (stop, task) = spawn_bound(harness.writer(), bindings, port);
    (harness, stop, task)
}

#[tokio::test(start_paused = true)]
async fn retrying_an_uncertain_source_does_not_revisit_its_quiet_neighbor() {
    let port = Arc::new(Unregistered::default());
    let (harness, stop, task) =
        spawn_source_group(961502, &["certified-quiet", "retry-only"], &port);
    let retry_entries = || port.retry_source_entries.load(Ordering::SeqCst);
    let quiet_entries = || port.snapshot_entries.load(Ordering::SeqCst) - retry_entries();
    polls(6).await;
    let initial_quiet = quiet_entries();
    assert!(initial_quiet > 0);
    assert!(retry_entries() > 0, "both sources were initially observed");

    port.fail_retry_source.store(true, Ordering::SeqCst);
    port.registry_revision.fetch_add(1, Ordering::SeqCst);
    polls(4).await;
    let retrying = retry_entries();
    assert_eq!(quiet_entries(), initial_quiet + 1);
    polls(4).await;
    assert!(retry_entries() > retrying, "the failed source remains due");
    assert_eq!(quiet_entries(), initial_quiet + 1);

    let before_recovery = port.snapshots.load(Ordering::SeqCst);
    port.fail_retry_source.store(false, Ordering::SeqCst);
    polls(4).await;
    assert_eq!(port.snapshots.load(Ordering::SeqCst), before_recovery + 1);
    assert_eq!(quiet_entries(), initial_quiet + 1);
    let recovered = retry_entries();
    polls(4).await;
    assert_eq!(
        retry_entries(),
        recovered,
        "the recovered source is now quiet"
    );

    port.registry_revision.fetch_add(1, Ordering::SeqCst);
    polls(4).await;
    assert_eq!(quiet_entries(), initial_quiet + 2);
    assert_eq!(retry_entries(), recovered + 1);
    halt(stop, task).await;
    assert!(harness.port.posts().is_empty());
    assert_eq!(harness.alarms.taken(), []);
}

#[tokio::test(start_paused = true)]
async fn custody_change_mid_retry_rechecks_skipped_prefix_after_final_pending_clears() {
    let port = Arc::new(Unregistered::default());
    let names = ["reader-a", "reader-b", "reader-c"];
    *port.observed_sources.lock().unwrap() = Some(Vec::new());
    let (harness, stop, task) = spawn_source_group(961503, &names, &port);
    polls(6).await;
    let take = || std::mem::take(port.observed_sources.lock().unwrap().as_mut().unwrap());
    let initial = take();
    let order = initial
        .iter()
        .take(3)
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    let mut named = order.clone();
    named.sort_unstable();
    assert_eq!(
        named, names,
        "three fresh readers were observed in the first offer"
    );
    let (prefix, middle) = (order[0], order[1]);

    *port.retry_source.lock().unwrap() = Some(middle.to_string());
    port.fail_retry_source.store(true, Ordering::SeqCst);
    port.retry_pending.store(true, Ordering::SeqCst);
    port.registry_revision.fetch_add(1, Ordering::SeqCst);
    polls(4).await;
    let before = take();
    assert_eq!(
        before
            .iter()
            .take(3)
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        order
    );
    assert!(before.len() > 3, "the failed middle was retried");
    assert!(before[3..].iter().all(|(name, _)| name == middle));

    let unchanged = port.work_stamp();
    port.change_custody_on_recovery
        .store(true, Ordering::SeqCst);
    polls(3).await;
    let after = take();
    assert_eq!(port.work_stamp(), unchanged);
    assert!(!port.retry_pending());
    assert_eq!(
        after
            .first()
            .map(|(name, revision)| (name.as_str(), *revision)),
        Some((middle, 0)),
        "recovery started after skipping the quiet prefix"
    );
    assert!(
        after
            .iter()
            .any(|(name, revision)| name == prefix && *revision == 1),
        "the skipped prefix must see the new custody revision even with no retry pending"
    );
    halt(stop, task).await;
    assert!(harness.port.posts().is_empty());
    assert_eq!(harness.alarms.taken(), []);
}

#[tokio::test(start_paused = true)]
async fn a_cut_source_is_not_observed_on_the_poll_that_halts_its_actor() {
    let (harness, path, _) = switched_over(&row("m0", "before the switch"));
    harness.gate.acquired();
    let port = Arc::new(Unregistered::default());
    let (_stop, task) = spawn_on(&harness, &port);
    append(&path, &row("m1", "first"));
    polls(6).await;
    let observed = port.snapshots.load(Ordering::SeqCst);
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_len(1).unwrap();
    polls(3).await;
    assert!(task.is_finished(), "the cut halts the actor");
    assert_eq!(port.snapshots.load(Ordering::SeqCst), observed);
}

struct IdleBindings {
    log: FakeBindings,
    source_checks: AtomicUsize,
    block_history: AtomicBool,
}

impl BindingEvents for IdleBindings {
    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        self.log.binding_events_since(channel, after)
    }

    fn binding_history(&self, channel: u64) -> Result<Vec<BindingEvent>, String> {
        if self.block_history.load(Ordering::SeqCst) {
            return Err("restart history temporarily unavailable".into());
        }
        self.log.binding_history(channel)
    }

    fn subscribe(&self, channel: u64) -> watch::Receiver<u64> {
        self.source_checks.fetch_add(1, Ordering::SeqCst);
        self.log.subscribe(channel)
    }
}

#[tokio::test(start_paused = true)]
async fn native_offer_recovers_a_seed_after_an_unreadable_restart_end() {
    use crate::services::tui_o::store::restart_end::{self, RestartEnd};
    use sha2::{Digest, Sha256};

    let channel = 89618385;
    let body = row("prior", "already delivered");
    let (harness, _, source) = switched_over_on(channel, &body);
    harness.gate.acquired();
    let bindings = Arc::new(IdleBindings {
        log: FakeBindings::new(),
        source_checks: AtomicUsize::new(0),
        block_history: AtomicBool::new(true),
    });
    let mut startup = bound(
        1,
        None,
        BindingTarget::Source(source.clone()),
        BindingCause::Startup,
        None,
    );
    startup.channel_id = channel;
    startup.execution_nonce = "e".repeat(32);
    restart_end::append(
        harness._runtime.path(),
        &RestartEnd {
            end_id: "restart-before-quiet-seed".into(),
            channel,
            provider: ShadowProvider::Claude,
            tmux_session: startup.tmux_session.clone(),
            execution_nonce: startup.execution_nonce.clone(),
            binding_seq: startup.seq,
            source,
            cutoff: body.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(&body)),
            open_after: body.len() as u64,
            native_turn_id: None,
        },
    )
    .unwrap();
    bindings.log.commit(startup);
    let port = Arc::new(Unregistered::default());
    let (stop, task) = spawn_bound(harness.writer(), bindings.clone(), &port);
    polls(6).await;
    assert!(port.offers.load(Ordering::SeqCst) > 0);
    assert_eq!(port.snapshots.load(Ordering::SeqCst), 0);

    bindings.block_history.store(false, Ordering::SeqCst);
    await_within(port.snapshot_seen.notified(), WAIT_CAP).await;
    assert!(port.snapshots.load(Ordering::SeqCst) > 0);
    assert_eq!(harness.alarms.taken(), []);
    halt(stop, task).await;
}

fn start_idle(
    channel: u64,
) -> (
    Harness,
    PathBuf,
    SourceId,
    Arc<IdleBindings>,
    watch::Sender<bool>,
    Actor,
) {
    let (harness, path, source) = switched_over_on(channel, &row("old", "already delivered"));
    harness.gate.acquired();
    let bindings = Arc::new(IdleBindings {
        log: FakeBindings::new(),
        source_checks: AtomicUsize::new(0),
        block_history: AtomicBool::new(false),
    });
    let mut startup = bound(
        1,
        None,
        BindingTarget::Source(source.clone()),
        BindingCause::Startup,
        None,
    );
    startup.channel_id = channel;
    bindings.log.commit(startup);
    let (stop, task) = spawn_with(harness.writer(), ShadowProvider::Claude, bindings.clone());
    (harness, path, source, bindings, stop, task)
}

async fn idle_window() {
    polls(10).await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
}

#[tokio::test(start_paused = true)]
async fn idle_tick_with_a_retired_codex_source_skips_until_the_turn_ends() {
    let channel = 838511;
    let provider = ShadowProvider::Codex;
    let (harness, path, old) = switched_over_on(channel, b"");
    let current = path.with_file_name("current.jsonl");
    std::fs::write(&current, b"").unwrap();
    let current_source = source_id_for("current", &current).unwrap();
    let mut store = harness.channel();
    store.attach_source(&current_source).unwrap();
    store.set_retired(&old, true).unwrap();
    store.set_binding_checkpoint(2).unwrap();
    drop(store);

    let bindings = Arc::new(IdleBindings {
        log: FakeBindings::new(),
        source_checks: AtomicUsize::new(0),
        block_history: AtomicBool::new(false),
    });
    for (seq, source) in [(1, old), (2, current_source)] {
        let mut startup = bound(
            seq,
            None,
            BindingTarget::Source(source),
            BindingCause::Startup,
            None,
        );
        startup.channel_id = channel;
        startup.provider = provider;
        bindings.log.commit(startup);
    }
    harness.gate.acquired();
    let write = |record: serde_json::Value| append(&current, format!("{record}\n").as_bytes());
    let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
    write(
        serde_json::json!({"type":"event_msg","timestamp":"2026-10-19T00:00:00Z","payload":{"type":"task_started","turn_id":"turn"}}),
    );
    write(
        serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","id":"answer","content":[{"type":"output_text","text":"answer"}]}}),
    );
    idle_window().await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["answer"]);

    let (stop, task) = spawn_with(harness.writer(), provider, bindings.clone());
    idle_window().await;
    let before = bindings.source_checks.load(Ordering::SeqCst);
    polls(3).await;
    assert_eq!(bindings.source_checks.load(Ordering::SeqCst), before);
    write(
        serde_json::json!({"type":"event_msg","timestamp":"2026-10-19T00:00:07Z","payload":{"type":"task_complete","turn_id":"turn"}}),
    );
    polls(3).await;
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["answer", "-# ⏱️ 7초 (09:00)"]);
}

#[tokio::test(start_paused = true)]
async fn idle_tick_hook_bind_wakes_and_posts_once_in_source_order() {
    let channel = 838502;
    let (harness, path, source, bindings, stop, task) = start_idle(channel);
    idle_window().await;
    append(&path, &row("tail", "old tail"));
    let next = path.with_file_name("next.jsonl");
    std::fs::write(&next, row("new", "new head")).unwrap();
    let next = source_id_for("next", &next).unwrap();
    let mut hop = bound(
        2,
        Some(&source),
        BindingTarget::Source(next),
        BindingCause::Clear,
        Some(&source),
    );
    hop.channel_id = channel;
    let before = bindings.source_checks.load(Ordering::SeqCst);
    bindings.log.commit(hop);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(bindings.source_checks.load(Ordering::SeqCst) > before);
    polls(16).await;
    assert_eq!(harness.port.posts(), ["old tail", "new head"]);
    halt(stop, task).await;
}

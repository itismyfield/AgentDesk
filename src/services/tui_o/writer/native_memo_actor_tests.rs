use super::*;
use crate::services::tui_o::writer::actor::native_input::{
    EvidencePort, NativePort, Snapshot, spawn_native,
};
use crate::services::tui_o::writer::input_facts::native::Observation;
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::test_support::wait::{WAIT_CAP, await_within};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

type Held<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[derive(Default)]
pub(super) struct Unregistered {
    snapshots: AtomicUsize,
    offers: AtomicUsize,
    registry_revision: std::sync::atomic::AtomicU64,
    snapshot_seen: tokio::sync::Notify,
    blocked: AtomicBool,
    snapshot_failed: AtomicBool,
}
impl EvidencePort for Unregistered {
    fn work_stamp(&self) -> std::task::Poll<Option<u64>> {
        if self.blocked.load(Ordering::SeqCst) {
            return std::task::Poll::Pending;
        }
        std::task::Poll::Ready(Some(self.registry_revision.load(Ordering::SeqCst)))
    }

    fn snapshot(&self, _: NoticeOrigin) -> Held<'_, Result<Snapshot, String>> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        self.snapshot_seen.notify_one();
        if self.snapshot_failed.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err("native registry snapshot temporarily unavailable".into())
            });
        }
        let revision = self.registry_revision.load(Ordering::SeqCst);
        let (generation, registrations) = (1, Default::default());
        Box::pin(async move {
            Ok(Snapshot {
                generation,
                registrations,
                registry_revisions: vec![revision],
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
            if known == Some(&[self.registry_revision.load(Ordering::SeqCst)]) {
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
    writer: ChannelWriter<FakePort, Arc<FakeLease>, impl AlarmSink + 'static>,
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
    use crate::services::tui_o::alarm::tests::{router, sent};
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
            failure: None,
        },
    )
    .unwrap();
    bindings.log.commit(startup);
    let port = Arc::new(Unregistered::default());
    let (alarms, recorder, health) = router(Some(channel + 1));
    let writer = ChannelWriter::new(
        harness.channel(),
        harness.gate.clone(),
        harness.port.clone(),
        harness.lease.clone(),
        alarms,
    );
    let (stop, task) = spawn_bound(writer, bindings.clone(), &port);
    polls(6).await;
    assert!(port.offers.load(Ordering::SeqCst) > 0);
    assert_eq!(port.snapshots.load(Ordering::SeqCst), 0);

    let current = || health.current_at(std::time::Instant::now());
    assert_eq!(current(), [format!("tui_o:halted:{channel}")]);
    let notices = sent(&recorder);
    assert!(matches!(notices.as_slice(), [(_, text)]
        if text.contains(&format!("on channel {channel}:"))
            && text.contains("restart history temporarily unavailable")));

    bindings.block_history.store(false, Ordering::SeqCst);
    await_within(port.snapshot_seen.notified(), WAIT_CAP).await;
    assert!(port.snapshots.load(Ordering::SeqCst) > 0);
    assert!(current().is_empty());
    assert_eq!(sent(&recorder), notices);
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

fn answers(h: &Harness) -> Vec<String> {
    h.port
        .posts()
        .into_iter()
        .filter(|post| !post.starts_with("-# ✅ 완료"))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn expired_spool_waits_for_initial_and_changed_native_observations() {
    use crate::services::tui_o::store::{SPOOL_DIR, spool::source_key};
    use std::time::{Duration, SystemTime};

    for first_pending in [true, false] {
        let (h, path, old) = switched_over(b"");
        h.gate.acquired();
        let end = format!(
            "{}\n",
            serde_json::json!({"type":"system","subtype":"stop_hook_summary",
            "timestamp":Utc::now().to_rfc3339()})
        );
        append(
            &path,
            &[row("old", "old answer"), end.as_bytes().to_vec()].concat(),
        );
        let mut writer = h.writer();
        let bindings = startup_log(&mut writer);
        let (stop, task) = spawn_with(writer, ShadowProvider::Claude, bindings.clone());
        polls(3).await;
        halt(stop, task).await;
        assert_eq!(answers(&h), ["old answer"]);
        assert_eq!(h.channel().retained_segments(&old), 1);
        let original = std::fs::read(&path).unwrap();
        let prefix = format!("{}-", source_key(&old));
        let segment = std::fs::read_dir(ledger_path(&h).with_file_name(SPOOL_DIR))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&prefix)
            })
            .unwrap();
        std::fs::File::open(&segment)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(8 * 86400))
            .unwrap();
        let next_path = path.with_file_name("next.jsonl");
        std::fs::write(
            &next_path,
            [row("next", "next answer"), end.into_bytes()].concat(),
        )
        .unwrap();
        let next = source_id_for("s2", &next_path).unwrap();
        let bind_next = || {
            bindings.commit(bound(
                2,
                Some(&old),
                BindingTarget::Source(next.clone()),
                BindingCause::Clear,
                Some(&old),
            ))
        };
        let port = Arc::new(Unregistered::default());
        if first_pending {
            port.blocked.store(true, Ordering::SeqCst);
            bind_next();
        }
        let (stop, task) = spawn_bound(h.writer(), bindings.clone(), &port);
        polls(3).await;
        if !first_pending {
            assert!(port.snapshots.load(Ordering::SeqCst) > 0);
            port.blocked.store(true, Ordering::SeqCst);
            port.registry_revision.fetch_add(1, Ordering::SeqCst);
            bind_next();
            polls(3).await;
        }
        assert!(!task.is_finished());
        assert_eq!(h.channel().binding_checkpoint().unwrap(), Some(2));
        assert_eq!(
            h.channel().retained_segments(&old),
            1,
            "native stamp is deferred, first_pending={first_pending}"
        );
        assert_eq!(answers(&h), ["old answer"]);
        let snapshots = port.snapshots.load(Ordering::SeqCst);
        let protected_ledger = std::fs::read(ledger_path(&h)).unwrap();

        port.snapshot_failed.store(true, Ordering::SeqCst);
        port.blocked.store(false, Ordering::SeqCst);
        polls(3).await;
        assert!(port.snapshots.load(Ordering::SeqCst) > snapshots);
        assert_eq!(
            h.channel().retained_segments(&old),
            1,
            "native offer is incomplete"
        );

        port.snapshot_failed.store(false, Ordering::SeqCst);
        port.registry_revision.fetch_add(1, Ordering::SeqCst);
        crate::services::tui_o::store::wake_writer(h.channel_id);
        polls(4).await;
        assert!(!task.is_finished());
        assert_eq!(
            h.channel().retained_segments(&old),
            0,
            "native registry is known and quiet"
        );
        assert_eq!(h.channel().retained_segments(&next), 1);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert!(
            std::fs::read(ledger_path(&h))
                .unwrap()
                .starts_with(&protected_ledger)
        );
        assert_eq!(answers(&h), ["old answer", "next answer"]);
        halt(stop, task).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_full_spool_collects_the_ended_source_so_the_next_answer_posts() {
    use std::time::Duration;

    let (h, path, old) = switched_over(b"");
    h.gate.acquired();
    let end = format!(
        "{}\n",
        serde_json::json!({"type":"system","subtype":"stop_hook_summary",
        "timestamp":Utc::now().to_rfc3339()})
    );
    append(
        &path,
        &[row("old", &"o".repeat(4096)), end.as_bytes().to_vec()].concat(),
    );
    let mut writer = h.writer();
    let bindings = startup_log(&mut writer);
    let (stop, task) = spawn_with(writer, ShadowProvider::Claude, bindings.clone());
    polls(6).await;
    halt(stop, task).await;
    let old_posts = answers(&h);
    assert_eq!(old_posts.concat().matches('o').count(), 4096);
    assert_eq!(h.channel().retained_segments(&old), 1);

    let next_path = path.with_file_name("next.jsonl");
    std::fs::write(
        &next_path,
        [row("next", "next answer"), end.into_bytes()].concat(),
    )
    .unwrap();
    let next = source_id_for("s2", &next_path).unwrap();
    bindings.commit(bound(
        2,
        Some(&old),
        BindingTarget::Source(next.clone()),
        BindingCause::Clear,
        Some(&old),
    ));
    let mut writer = h.writer();
    writer.store().set_retired(&old, true).unwrap();
    let cap = writer.store().spool_bytes();
    writer.store().set_limits_for_test(u64::MAX, cap);
    let port = Arc::new(Unregistered::default());
    let (stop, task) = spawn_bound(writer, bindings, &port);
    polls(6).await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    polls(6).await;

    assert_eq!(h.alarms.taken(), [WriterAlarm::SpoolFull]);
    assert!(!task.is_finished());
    assert!(port.snapshots.load(Ordering::SeqCst) > 0);
    assert_eq!(h.channel().retained_segments(&old), 0);
    assert_eq!(h.channel().retained_segments(&next), 1);
    assert_eq!(
        answers(&h),
        [old_posts, vec!["next answer".into()]].concat()
    );
    halt(stop, task).await;
}

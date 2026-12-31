use super::*;
use crate::services::session_host::terminal_choice::{Range, install_ranges};
use crate::services::tui_input::human_frame::history::v2::{
    Source,
    native::{Disposition, EvidenceRegistration, Ticket, frame_hashes},
};
use crate::services::tui_o::writer::actor::native_input::{
    EvidencePort, NativePort, NoticeOwner, ReceiptReply, Snapshot, spawn_native,
};
use crate::services::tui_o::writer::input_facts::native::{
    Observation, Registration, exact_hashes,
};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use crate::services::tui_o::writer::test_support::switched_over_with_session;
use crate::test_support::wait::{WAIT_CAP, await_within};
use serde_json::json;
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

fn spawn_bound(
    writer: ChannelWriter<FakePort, Arc<FakeLease>, impl AlarmSink + 'static>,
    provider: ShadowProvider,
    bindings: Arc<impl BindingEvents>,
    port: &Arc<impl EvidencePort + 'static>,
) -> (watch::Sender<bool>, Actor) {
    let (stop, stopped) = watch::channel(false);
    let config = crate::services::tui_o::writer::WriterConfig {
        enabled: true,
        producer_absent: false,
    };
    let projections = (
        stopped,
        watch::channel(false).0,
        crate::services::tui_o::writer::actor::Owing::default(),
    );
    let inner = port.clone() as Arc<dyn EvidencePort>;
    let native = Some(NativePort { inner });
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
    let (stop, task) = spawn_bound(writer, ShadowProvider::Claude, bindings.clone(), &port);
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
        let (stop, task) = spawn_bound(h.writer(), ShadowProvider::Claude, bindings.clone(), &port);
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
    let (stop, task) = spawn_bound(writer, ShadowProvider::Claude, bindings, &port);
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

#[derive(Default)]
struct Inputs {
    registered: std::sync::Mutex<Vec<Registration>>,
    finished: std::sync::Mutex<Vec<(u64, Disposition)>>,
    direct_runs: std::sync::Mutex<Vec<(u64, u64)>>,
}

impl Inputs {
    fn update(&self, ticket: &Ticket, change: impl FnOnce(&mut EvidenceRegistration)) {
        let mut registered = self.registered.lock().unwrap();
        let mut owners = registered.iter_mut();
        let owner = owners.find(|owner| owner.ticket == *ticket).unwrap();
        change(Arc::make_mut(owner));
    }
}

impl EvidencePort for Inputs {
    fn notice_owner(
        &self,
        _: &NoticeOrigin,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<NoticeOwner, String> {
        Ok(NoticeOwner::Injected)
    }

    fn snapshot(&self, _: NoticeOrigin) -> Held<'_, Result<Snapshot, String>> {
        let registrations = self.registered.lock().unwrap().clone().into();
        Box::pin(async move {
            Ok(Snapshot {
                generation: 1,
                registrations,
                registry_revisions: Vec::new(),
                has_open_barrier: false,
            })
        })
    }

    fn receipt(
        &self,
        observed: Observation,
        _: Observation,
        _: NoticeOrigin,
    ) -> Held<'_, Result<ReceiptReply, String>> {
        let receipt = &observed.receipts[0];
        let row = receipt.record().1.to_owned();
        self.update(receipt.identity().1, |owner| owner.receipts.push(row));
        Box::pin(async { Ok(ReceiptReply::Recorded) })
    }

    fn offer(
        &self,
        observed: Observation,
        _: Observation,
        index: usize,
        _: NoticeOrigin,
    ) -> Held<'_, Result<bool, String>> {
        let evidence = &observed.evidence[index];
        let message = evidence.ticket.key.primary().unwrap();
        let ended = (message, evidence.disposition.clone());
        self.finished.lock().unwrap().push(ended);
        self.update(&evidence.ticket, |owner| owner.candidate = false);
        Box::pin(async { Ok(true) })
    }

    fn save_ticketless(
        &self,
        _: &NoticeOrigin,
        runs: Vec<crate::domain::human_input::native_source::TranscriptRange>,
        _: &Arc<tokio::sync::Mutex<u64>>,
    ) -> bool {
        let direct = runs.iter().filter(|run| run.discord.is_none());
        let direct = direct.map(|run| (run.start, run.end));
        self.direct_runs.lock().unwrap().extend(direct);
        true
    }

    fn retry(&self) -> Held<'_, ()> {
        Box::pin(async {})
    }
}

fn input(
    (channel, provider): (u64, ShadowProvider),
    source: &SourceId,
    message: u64,
    text: &str,
) -> Registration {
    let name = match provider {
        ShadowProvider::Claude => "claude",
        ShadowProvider::Codex => "codex",
    };
    let native = Source {
        origin: Source::origin(
            json!({"host": "herdr_core", "owner": "tmux", "execution_nonce": "nonce"}),
            name.into(),
            source.session_id.clone(),
            source.path.clone(),
        ),
        file: [source.dev, source.ino],
        offset: source.path.metadata().unwrap().len(),
        binding_watermark: None,
    };
    let key = json!({
        "identity": {"primary": message, "sources": [{"message_id": message, "queued_generation": 1}]},
        "attempt": {"nonce": format!("attempt-{message}"), "provider": name, "target": native.target,
            "source": {"kind": "existing", "session_id": native.session_id,
                "transcript": native.transcript, "file": native.file, "offset": native.offset}}});
    Arc::new(EvidenceRegistration {
        namespace: "official-range".into(),
        ticket: Ticket {
            key: key.into(),
            channel_id: channel,
            source: Some(native),
            owning_episode: None,
            extra: Default::default(),
        },
        frame_hash: frame_hashes(text).remove(0),
        devices: Vec::new(),
        exact_frame_hash: exact_hashes(text).remove(0),
        receipts: Vec::new(),
        candidate: true,
        absorbed_membership: None,
        not_sent: false,
        barrier: None,
    })
}

fn turn(provider: ShadowProvider, id: &str, official: bool) -> Vec<u8> {
    let at = Utc::now().to_rfc3339();
    if provider == ShadowProvider::Claude {
        let prompt = json!({"type": "user", "uuid": format!("in-{id}"), "sessionId": "s1",
            "timestamp": at, "message": {"role": "user", "content": format!("ask {id}")}});
        let mut rows = line(prompt);
        rows.extend(row(id, &format!("answer {id}")));
        if !official {
            let end = json!({"type": "system", "subtype": "turn_duration", "timestamp": at});
            rows.extend(line(end));
        }
        return rows;
    }
    let event = |kind: &str| {
        line(json!({"type": "event_msg", "timestamp": at,
            "payload": {"type": kind, "turn_id": id}}))
    };
    let message = |role: &str, kind: &str, text: String| {
        let content = json!([{"type": kind, "text": text}]);
        let payload = json!({"type": "message", "role": role, "id": format!("{role}-{id}"),
            "content": content, "internal_chat_message_metadata_passthrough": {"turn_id": id}});
        line(json!({"type": "response_item", "timestamp": at, "payload": payload}))
    };
    [
        event("task_started"),
        message("user", "input_text", format!("ask {id}")),
        message("assistant", "output_text", format!("answer {id}")),
        event("task_complete"),
    ]
    .concat()
}

fn line(value: serde_json::Value) -> Vec<u8> {
    format!("{value}\n").into_bytes()
}

fn anchored_answers(h: &Harness) -> Vec<(String, Option<u64>)> {
    let replies = h.port.reply_to.lock().unwrap().clone();
    let posts = h.port.posts();
    assert_eq!(posts.len(), replies.len());
    let posts = posts.into_iter().zip(replies);
    posts
        .filter(|(post, _)| post.starts_with("answer"))
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Began {
    OnScreen,
    Officially,
    OfficiallyAfterClear,
}

async fn official_round_trips(channel: u64, provider: ShadowProvider, began: Began) {
    const FIRST: u64 = 1_585_470_000_000_000_001;
    let bindings = Arc::new(FakeBindings::new());
    let bind = |seq, old: Option<&SourceId>, new: &SourceId, cause| {
        let mut event = bound(seq, old, BindingTarget::Source(new.clone()), cause, None);
        (event.channel_id, event.provider) = (channel, provider);
        bindings.commit(event);
    };
    let (h, cleared) = match began {
        Began::OnScreen | Began::Officially => {
            (Harness::build_channel(channel, |_| Vec::new()), None)
        }
        Began::OfficiallyAfterClear => {
            let (h, _, cleared) = switched_over_with_session(channel, "s0", b"");
            bind(1, None, &cleared, BindingCause::Startup);
            (h, Some(cleared))
        }
    };
    h.gate.acquired();
    let path = h._runtime.path().join("conversation.jsonl");
    std::fs::write(&path, b"").unwrap();
    let source = source_id_for("s1", &path).unwrap();
    if provider == ShadowProvider::Codex {
        let meta = json!({"type": "session_meta", "payload": {"id": "s1"}});
        append(&path, &line(meta));
    }
    let end = || path.metadata().unwrap().len();
    let inputs = Arc::new(Inputs::default());
    let (stop, task) = spawn_bound(h.writer(), provider, bindings.clone(), &inputs);
    let (mut ranges, mut sent) = (Vec::<Range>::new(), Vec::new());
    if began == Began::OnScreen {
        bind(1, None, &source, BindingCause::Startup);
    } else {
        append(&path, &turn(provider, "official-0", true));
        ranges.push(Range {
            provider: String::new(),
            conversation: source.session_id.clone(),
            file: Some(path.canonicalize().unwrap()),
            from: 0,
            to: Some(end()),
        });
        install_ranges(channel, ranges.clone());
        if provider == ShadowProvider::Codex {
            let applied = json!({"type": "thread_settings_applied", "thread_settings": {}});
            append(
                &path,
                &line(json!({"type": "event_msg", "payload": applied})),
            );
        }
        let seq = 1 + u64::from(cleared.is_some());
        bind(seq, cleared.as_ref(), &source, BindingCause::Resume);
    }
    polls(5).await;
    assert_eq!(h.alarms.taken(), [], "before any input");
    for round in 0..3 {
        if round > 0 {
            ranges.push(Range {
                provider: String::new(),
                conversation: source.session_id.clone(),
                file: Some(path.canonicalize().unwrap()),
                from: end(),
                to: None,
            });
            install_ranges(channel, ranges.clone());
            append(&path, &turn(provider, &format!("official-{round}"), true));
            polls(5).await;
            ranges.last_mut().unwrap().to = Some(end());
            install_ranges(channel, ranges.clone());
        }
        for _ in 0..2 {
            let message = FIRST + sent.len() as u64;
            let registration = input(
                (channel, provider),
                &source,
                message,
                &format!("ask {message}"),
            );
            inputs.registered.lock().unwrap().push(registration);
            append(&path, &turn(provider, &message.to_string(), false));
            sent.push(message);
            polls(5).await;
            let closed: Vec<_> = sent.iter().map(|id| (*id, Disposition::Executed)).collect();
            assert_eq!(*inputs.finished.lock().unwrap(), closed, "round={round}");
            let answers: Vec<_> = sent
                .iter()
                .map(|id| (format!("answer {id}"), Some(*id)))
                .collect();
            assert_eq!(anchored_answers(&h), answers, "round={round}");
            assert_eq!(*inputs.direct_runs.lock().unwrap(), [], "round={round}");
            assert_eq!(h.alarms.taken(), [], "round={round}");
        }
    }
    halt(stop, task).await;

    let answers = anchored_answers(&h);
    inputs.finished.lock().unwrap().clear();
    let stuck = inputs.registered.lock().unwrap().last().unwrap().clone();
    inputs.update(&stuck.ticket, |owner| {
        (owner.candidate, owner.receipts) = (true, Vec::new());
    });
    let (stop, task) = spawn_bound(h.writer(), provider, bindings, &inputs);
    polls(5).await;
    let released = [(*sent.last().unwrap(), Disposition::Executed)];
    assert_eq!(*inputs.finished.lock().unwrap(), released);
    assert_eq!(anchored_answers(&h), answers);
    assert_eq!(*inputs.direct_runs.lock().unwrap(), []);
    assert_eq!(h.alarms.taken(), []);
    halt(stop, task).await;
    install_ranges(channel, Vec::new());
}

#[tokio::test(start_paused = true)]
async fn claude_inputs_after_each_return_from_the_official_mode_close_their_own_turn() {
    official_round_trips(88340001, ShadowProvider::Claude, Began::OnScreen).await;
}

#[tokio::test(start_paused = true)]
async fn codex_inputs_after_each_return_from_the_official_mode_close_their_own_turn() {
    official_round_trips(88340002, ShadowProvider::Codex, Began::OnScreen).await;
}

#[tokio::test(start_paused = true)]
async fn claude_conversation_begun_officially_answers_on_screen() {
    official_round_trips(88340003, ShadowProvider::Claude, Began::Officially).await;
    official_round_trips(
        88340004,
        ShadowProvider::Claude,
        Began::OfficiallyAfterClear,
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn codex_conversation_begun_officially_answers_on_screen() {
    official_round_trips(88340005, ShadowProvider::Codex, Began::Officially).await;
    official_round_trips(88340006, ShadowProvider::Codex, Began::OfficiallyAfterClear).await;
}

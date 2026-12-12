//! The real managed host follows committed binding notices and a frozen first source.

use super::late_host::{Legacy, closed, seed};
use super::*;
use crate::services::tui_o::cutover::{BodyClaim, BodySend, claim_then_send};
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingEvents, BindingEvidence, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::host::{FencedFacts, ManagedWriterHandle, start_managed};
use std::sync::atomic::AtomicU64;
use std::time::Duration;
use tokio::sync::watch;

struct Log {
    on_read: Mutex<Option<Box<dyn FnMut() -> bool + Send>>>,
    channel: u64,
    events: Mutex<Vec<BindingEvent>>,
    history: Mutex<Option<Vec<BindingEvent>>>,
    notice: Option<watch::Sender<u64>>,
    reads: AtomicUsize,
    order: Mutex<Vec<&'static str>>,
}

impl Log {
    fn new(closed: bool) -> Arc<Self> {
        Self::for_channel(closed, CHANNEL)
    }
    fn for_channel(closed: bool, channel: u64) -> Arc<Self> {
        Arc::new(Self {
            on_read: Mutex::default(),
            channel,
            events: Mutex::default(),
            history: Mutex::default(),
            notice: (!closed).then(|| watch::channel(0).0),
            reads: AtomicUsize::new(0),
            order: Mutex::default(),
        })
    }
    fn replace(&self, events: Vec<BindingEvent>) {
        let seq = events.last().map_or(0, |event| event.seq);
        *self.events.lock().unwrap() = events;
        if let Some(notice) = &self.notice {
            notice.send_replace(seq);
        }
    }
}

impl BindingEvents for Log {
    fn binding_history(&self, channel: u64) -> Result<Vec<BindingEvent>, String> {
        let history = self.history.lock().unwrap().clone();
        history.map_or_else(|| self.binding_events_since(channel, 0), Ok)
    }

    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        assert_eq!(channel, self.channel);
        self.order.lock().unwrap().push("read");
        self.reads.fetch_add(1, Ordering::SeqCst);
        let callback = self.on_read.lock().unwrap().take();
        if let Some(mut callback) = callback {
            if !callback() {
                *self.on_read.lock().unwrap() = Some(callback);
            }
        }
        Ok(self
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.seq > after)
            .cloned()
            .collect())
    }
    fn subscribe(&self, channel: u64) -> watch::Receiver<u64> {
        assert_eq!(channel, self.channel);
        self.order.lock().unwrap().push("subscribe");
        self.notice
            .as_ref()
            .map_or_else(|| watch::channel(0).1, watch::Sender::subscribe)
    }
}

struct Io {
    base: Arc<TestIo>,
    log: Arc<Log>,
    other: Option<Arc<Log>>,
    /// Runs once as the next custody is read, before it is returned.
    on_custody: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl HostIo for Io {
    type Port = FakePort;
    type Lease = Arc<FakeLease>;
    type Alarms = Raised;
    type Bindings = Log;
    fn port(&self) -> impl Future<Output = Arc<FakePort>> + Send {
        self.base.port()
    }
    fn lease(&self) -> Self::Lease {
        self.base.lease()
    }
    fn alarms(&self) -> Raised {
        self.base.alarms()
    }
    fn bindings(&self, channel: u64, _: ShadowProvider) -> Arc<Log> {
        if channel == CHANNEL {
            self.log.clone()
        } else {
            self.other.as_ref().unwrap().clone()
        }
    }
    fn activation_facts(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
        self.base.activation_facts(channel, provider)
    }
    fn intake_fence(
        &self,
        channel: u64,
        provider: ShadowProvider,
    ) -> impl Future<Output = Result<FencedFacts, String>> + Send {
        self.base.intake_fence(channel, provider)
    }
    fn local_custody(&self, channel: u64, provider: ShadowProvider) -> Result<Custody, String> {
        if let Some(hook) = self.on_custody.lock().unwrap().take() {
            hook();
        }
        self.base.local_custody(channel, provider)
    }
    fn legacy(&self) -> Arc<dyn LegacyView> {
        self.base.legacy()
    }
    fn legacy_busy(&self, channel: u64) -> impl Future<Output = bool> + Send {
        self.base.legacy_busy(channel)
    }
    fn relaying(&self, channel: u64) -> bool {
        self.base.relaying(channel)
    }
    fn adopted(&self, channel: u64, provider: ShadowProvider) {
        self.base.adopted(channel, provider);
    }
    fn late_adopt_enabled(&self) -> bool {
        self.base.late_adopt_enabled()
    }
}

fn event(seq: u64, record: BindingRecord) -> BindingEvent {
    let at = Utc::now();
    BindingEvent {
        seq,
        channel_id: CHANNEL,
        provider: ShadowProvider::Claude,
        tmux_session: "binding-host".into(),
        execution_nonce: "binding-host".into(),
        record,
        committed_at: at,
    }
}

fn bound(seq: u64, source: SourceId) -> BindingEvent {
    event(
        seq,
        BindingRecord::Bound {
            old: None,
            new: BindingTarget::Source(source),
            cause: BindingCause::Startup,
            parent_hint: None,
            evidence: BindingEvidence {
                hook_event: "SessionStart".into(),
                received_at: Utc::now(),
                reclaims: false,
            },
        },
    )
}

fn audit(seq: u64) -> BindingEvent {
    event(
        seq,
        BindingRecord::Rejected {
            detail: "audit only".into(),
            closes: None,
        },
    )
}

struct Fixture {
    harness: Harness,
    path: PathBuf,
    io: Arc<Io>,
    legacy: Arc<Legacy>,
    ready: Arc<Readiness>,
    old: Arc<Mutex<Vec<String>>>,
    _boot: test_override::ChannelsGuard,
}

impl Fixture {
    fn new(closed_notice: bool) -> Self {
        let (harness, path) = fresh(|_| Vec::new());
        harness.gate.acquired();
        let boot = seed(&harness, false);
        let base = TestIo::over(&harness);
        base.late_enabled.store(true, Ordering::SeqCst);
        let legacy = Arc::new(Legacy {
            path: path.clone(),
            frontier: AtomicU64::new(0),
        });
        *base.legacy.lock().unwrap() = Some(legacy.clone());
        Self {
            harness,
            path,
            io: Arc::new(Io {
                base,
                log: Log::new(closed_notice),
                other: None,
                on_custody: Mutex::default(),
            }),
            legacy,
            ready: Arc::default(),
            old: Arc::default(),
            _boot: boot,
        }
    }
    fn start(&self) -> ManagedWriterHandle {
        let mut handles = start_managed(
            ShadowProvider::Claude,
            true,
            cutover::boot_ownership(),
            || HostParts {
                io: self.io.clone(),
                runtime_root: Some(root(&self.harness)),
                gate: self.harness.gate.clone(),
                readiness: self.ready.clone(),
            },
        );
        assert_eq!(handles.len(), 1, "a real host must be created");
        handles.pop().unwrap()
    }
}

async fn spin() {
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn codex_policy_hidden_source_never_seals_an_empty_binding_prefix() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::codex_policy_hidden_source_never_seals_an_empty_binding_prefix"
    )) {
        return;
    }
    for during_fence in [false, true] {
        let f = Fixture::new(false);
        let candidate =
            test_override::with_channels(|boot| boot.unwrap().candidate(CHANNEL).unwrap().clone());
        let mut source = bound(1, source_id_for("s1", &f.path).unwrap());
        source.provider = ShadowProvider::Codex;
        let mut rejected = audit(1);
        rejected.provider = ShadowProvider::Codex;
        f.io.log.replace(vec![rejected]);
        let log = f.io.log.clone();
        let reveal = move || *log.history.lock().unwrap() = Some(vec![source]);
        if during_fence {
            *f.io.base.on_facts.lock().unwrap() = Some(Box::new(reveal));
        } else {
            reveal();
        }
        let activation = crate::services::tui_o::writer::late_adopt::activate(
            &*f.io,
            CHANNEL,
            ShadowProvider::Codex,
            &f.harness.store,
            &*f.io.log,
            &candidate,
            &f.harness.gate,
        );
        tokio::pin!(activation);
        assert!(futures::poll!(activation).is_pending());
        assert_eq!(candidate.peek(), Adoption::Deferred);
        assert!(f.harness.store.read_init(CHANNEL).unwrap().is_none());
        assert_eq!(
            f.io.base.calls().contains(&("fence", CHANNEL)),
            during_fence
        );
    }
}

#[tokio::test(start_paused = true)]
async fn late_adopt_rotation_at_the_stalled_commit_keeps_the_reservation() {
    use crate::services::tui_o::writer::activation::test_hook::{self, Step};
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_rotation_at_the_stalled_commit_keeps_the_reservation"
    )) {
        return;
    }
    let f = Fixture::new(false);
    f.io.base.busy.store(true, Ordering::SeqCst);
    append(&f.path, &[row("old", "old answer"), closed()].concat());
    let first = bound(1, source_id_for("s1", &f.path).unwrap());
    f.io.log.replace(vec![first.clone()]);
    let next = f.harness._runtime.path().join("next.jsonl");
    std::fs::write(&next, b"").unwrap();
    let second = bound(2, source_id_for("s2", &next).unwrap());
    let log = f.io.log.clone();
    test_hook::set(CHANNEL, Step::BeforeLock, move || {
        log.replace(vec![first, second]);
        Ok(())
    });
    let handle = f.start();
    tokio::time::sleep(Duration::from_secs(41 * 60)).await;
    assert_eq!(f.io.log.events.lock().unwrap().len(), 2);
    assert_eq!(adoption(CHANNEL), Adoption::Deferred);
    assert!(f.io.base.alarms.released().is_empty());
    assert!(f.harness.store.read_init(CHANNEL).unwrap().is_none());
    handle.stop_and_join().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn late_adopt_binding_legacy_send_while_the_boundary_reads_custody_keeps_the_whole_history() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_binding_legacy_send_while_the_boundary_reads_custody_keeps_the_whole_history"
    )) {
        return;
    }
    let f = Fixture::new(false);
    let mut sources = Vec::new();
    for name in ["first", "second"] {
        let path = f.harness._runtime.path().join(format!("{name}.jsonl"));
        std::fs::write(
            &path,
            [row(name, "delivered before a restart"), closed()].concat(),
        )
        .unwrap();
        sources.push(source_id_for(name, &path).unwrap());
    }
    append(&f.path, &row("binding-old", "old delivered payload"));
    append(&f.path, &closed());
    let end = std::fs::metadata(&f.path).unwrap().len();
    f.legacy.frontier.store(end, Ordering::SeqCst);
    sources.push(source_id_for("s1", &f.path).unwrap());
    let events = (sources.iter().enumerate())
        .map(|(index, source)| bound(index as u64 + 1, source.clone()))
        .collect();
    f.io.log.replace(events);
    // A Legacy body completes between the boundary's first look at its sends and its custody read.
    *f.io.on_custody.lock().unwrap() = Some(Box::new(|| {
        let claim = Some(BodyClaim::new(CHANNEL, Some(ClaudeTui)));
        let sent = futures::executor::block_on(claim_then_send(claim, || async {}));
        assert_eq!(sent.unwrap(), BodySend::Sent(()));
    }));
    let handle = f.start();
    for _ in 0..10 {
        tokio::time::advance(Duration::from_secs(5)).await;
        spin().await;
    }
    test_override::with_channels(|boot| {
        assert_eq!(boot.unwrap().candidate(CHANNEL).unwrap().sends(), (1, 1))
    });
    assert_eq!(adoption(CHANNEL), Adoption::Released);
    let (rotated, first) = (sources[1].path.display(), sources[0].path.display());
    let expected = format!(
        "source {rotated} was bound while the adoption waited (seq 2; baseline {first}@1; boundary 0;"
    );
    let released = f.io.base.alarms.released();
    assert!(
        released
            .iter()
            .any(|(_, detail)| detail.contains(&expected)),
        "{released:?}"
    );
    assert!(!init_path(&f.harness, CHANNEL).exists());
    assert!(f.harness.port.posts().is_empty());
    handle.stop_and_join().await.unwrap();
}

#[path = "late_adopt_child_boundary_tests.rs"]
mod child_boundaries;

#[path = "late_adopt_childheld_tests.rs"]
mod childheld;

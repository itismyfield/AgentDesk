//! The real managed host follows committed binding notices and a frozen first source.

use super::late_host::{closed, seed};
use super::*;
use crate::services::tui_o::writer::binding::{
    BindingCause, BindingEvent, BindingEvents, BindingEvidence, BindingRecord, BindingTarget,
};
use crate::services::tui_o::writer::host::{FencedFacts, ManagedWriterHandle, start_managed};
use tokio::sync::watch;

struct Log {
    events: Mutex<Vec<BindingEvent>>,
    history: Mutex<Option<Vec<BindingEvent>>>,
    notice: watch::Sender<u64>,
}

impl Log {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::default(),
            history: Mutex::default(),
            notice: watch::channel(0).0,
        })
    }

    fn replace(&self, events: Vec<BindingEvent>) {
        let seq = events.last().map_or(0, |event| event.seq);
        *self.events.lock().unwrap() = events;
        self.notice.send_replace(seq);
    }
}

impl BindingEvents for Log {
    fn binding_history(&self, channel: u64) -> Result<Vec<BindingEvent>, String> {
        let history = self.history.lock().unwrap().clone();
        history.map_or_else(|| self.binding_events_since(channel, 0), Ok)
    }

    fn binding_events_since(&self, channel: u64, after: u64) -> Result<Vec<BindingEvent>, String> {
        assert_eq!(channel, CHANNEL);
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
        assert_eq!(channel, CHANNEL);
        self.notice.subscribe()
    }
}

struct Io {
    base: Arc<TestIo>,
    log: Arc<Log>,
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
        assert_eq!(channel, CHANNEL);
        self.log.clone()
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
        self.base.local_custody(channel, provider)
    }
    fn intake_busy(&self, channel: u64) -> impl Future<Output = bool> + Send {
        self.base.intake_busy(channel)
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
    ready: Arc<Readiness>,
    _boot: test_override::ChannelsGuard,
}

impl Fixture {
    fn new() -> Self {
        let (harness, path) = fresh(|_| Vec::new());
        harness.gate.acquired();
        let boot = seed(&harness, false);
        let base = TestIo::over(&harness);
        base.late_enabled.store(true, Ordering::SeqCst);
        Self {
            harness,
            path,
            io: Arc::new(Io {
                base,
                log: Log::new(),
            }),
            ready: Arc::default(),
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

#[tokio::test(start_paused = true)]
async fn codex_policy_hidden_source_never_seals_an_empty_binding_prefix() {
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::codex_policy_hidden_source_never_seals_an_empty_binding_prefix"
    )) {
        return;
    }
    for during_fence in [false, true] {
        let f = Fixture::new();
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
    let f = Fixture::new();
    append(&f.path, &[row("old", "old answer"), closed()].concat());
    let first = bound(1, source_id_for("s1", &f.path).unwrap());
    f.io.log.replace(vec![first.clone()]);
    let next = f.harness._runtime.path().join("next.jsonl");
    std::fs::write(&next, b"").unwrap();
    let second = bound(2, source_id_for("s2", &next).unwrap());
    let log = f.io.log.clone();
    let io = f.io.base.clone();
    test_hook::set(CHANNEL, Step::BeforeLock, move || {
        log.replace(vec![first, second]);
        io.busy.store(true, Ordering::SeqCst);
        Ok(())
    });
    let handle = f.start();
    polls(3).await;
    assert_eq!(f.io.log.events.lock().unwrap().len(), 2);
    assert_eq!(adoption(CHANNEL), Adoption::Deferred);
    assert!(f.io.base.alarms.released().is_empty());
    assert!(f.harness.store.read_init(CHANNEL).unwrap().is_none());
    handle.stop_and_join().await.unwrap();
}

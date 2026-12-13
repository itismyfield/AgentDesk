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

#[tokio::test(start_paused = true)]
async fn late_adopt_rotated_closed_sources_commit_at_eof() {
    use crate::services::tui_o::writer::late_adopt;
    use std::time::Duration;

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_adopt_rotated_closed_sources_commit_at_eof"
    )) {
        return;
    }
    for newest in [2, 3] {
        let f = Fixture::new();
        let candidate =
            test_override::with_channels(|boot| boot.unwrap().candidate(CHANNEL).unwrap().clone());
        f.io.base.busy.store(true, Ordering::SeqCst);
        append(&f.path, &[row("old", "old answer"), closed()].concat());
        let mut events = vec![bound(1, source_id_for("s1", &f.path).unwrap())];
        f.io.log.replace(events.clone());

        let activation = late_adopt::activate(
            &*f.io,
            CHANNEL,
            ShadowProvider::Claude,
            &f.harness.store,
            &*f.io.log,
            &candidate,
            &f.harness.gate,
        );
        tokio::pin!(activation);
        assert!(futures::poll!(activation.as_mut()).is_pending());
        assert_eq!(
            candidate.late_adoption_reason(),
            Some("no unique transcript bound since the floor")
        );

        let transcript = |seq| root(&f.harness).join(format!("rotated-{seq}.jsonl"));
        for seq in 2..=newest {
            let path = transcript(seq);
            let session = format!("s{seq}");
            let mut answer: serde_json::Value =
                serde_json::from_slice(&row("rotated", "already relayed")).unwrap();
            answer["sessionId"] = serde_json::json!(&session);
            std::fs::write(&path, format!("{answer}\n")).unwrap();
            if seq < newest {
                append(&path, &closed());
            }
            events.push(bound(seq, source_id_for(&session, &path).unwrap()));
            f.io.log.replace(events.clone());
            assert!(futures::poll!(activation.as_mut()).is_pending());
        }
        assert_eq!(candidate.peek(), Adoption::Deferred);
        assert!(f.harness.store.read_init(CHANNEL).unwrap().is_none());

        f.io.base.busy.store(false, Ordering::SeqCst);
        f.io.log.notice.send_replace(newest);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), activation.as_mut())
                .await
                .is_err()
        );
        assert_eq!(candidate.peek(), Adoption::Deferred);
        assert!(f.harness.store.read_init(CHANNEL).unwrap().is_none());

        let current = transcript(newest);
        append(&current, &closed());
        assert!(
            tokio::time::timeout(Duration::from_secs(6), activation)
                .await
                .expect("a closed rotated source must commit on the next retry")
        );
        assert_eq!(candidate.peek(), Adoption::Committed);
        let init = f.harness.store.read_init(CHANNEL).unwrap().unwrap();
        assert_eq!(
            init.sources[0].source_id,
            source_id_for(&format!("s{newest}"), &current).unwrap()
        );
        assert_eq!(
            init.sources[0].delivery_start,
            std::fs::metadata(&current).unwrap().len()
        );
        assert!(f.io.base.alarms.0.lock().unwrap().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn late_eof_final_and_held_refusals_stop_before_retry_wait() {
    use crate::services::tui_o::store::{ERA_FILE, STORE_DIR_NAME, fault};
    use crate::services::tui_o::writer::activation::test_hook::{self, Step};
    use crate::services::tui_o::writer::late_adopt;
    use std::time::Duration;

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::late_eof_final_and_held_refusals_stop_before_retry_wait"
    )) {
        return;
    }
    for held in [true, false] {
        let f = Fixture::new();
        let candidate =
            test_override::with_channels(|boot| boot.unwrap().candidate(CHANNEL).unwrap().clone());
        append(&f.path, &[row("old", "old answer"), closed()].concat());
        let mut first = bound(1, source_id_for("s1", &f.path).unwrap());
        let era = root(&f.harness).join(STORE_DIR_NAME).join(ERA_FILE);
        let failure = held.then(|| {
            fault::plant(
                &era,
                fault::Step::Write,
                std::io::ErrorKind::StorageFull,
                Some(1),
            )
        });
        if !held {
            let other = root(&f.harness).join("named.jsonl");
            std::fs::write(&other, b"").unwrap();
            let BindingRecord::Bound { parent_hint, .. } = &mut first.record else {
                unreachable!()
            };
            *parent_hint = Some(source_id_for("named", &other).unwrap());
            test_hook::set(CHANNEL, Step::AfterFence, move || {
                append(
                    &other,
                    &row("grew", "a named-only source is no longer empty"),
                );
                Ok(())
            });
        }
        f.io.log.replace(vec![first]);
        let activation = late_adopt::activate(
            &*f.io,
            CHANNEL,
            ShadowProvider::Claude,
            &f.harness.store,
            &*f.io.log,
            &candidate,
            &f.harness.gate,
        );
        assert!(
            !tokio::time::timeout(Duration::from_secs(1), activation)
                .await
                .expect("terminal refusal must return before the five-second wake")
        );
        assert_eq!(
            candidate.peek(),
            if held {
                Adoption::Held
            } else {
                Adoption::Released
            }
        );
        assert!(f.harness.store.read_era().unwrap().is_none());
        assert_eq!(f.harness.store.read_init(CHANNEL).unwrap().is_some(), held);
        let alarms = f.io.base.alarms.0.lock().unwrap();
        match (held, alarms.as_slice()) {
            (true, [(CHANNEL, WriterAlarm::Halted { detail })]) => {
                assert!(detail.contains("first activation: init:"), "{detail}");
            }
            (false, [(CHANNEL, WriterAlarm::Released { detail })]) => {
                assert!(detail.contains("already holds"), "{detail}");
            }
            _ => panic!("unexpected terminal alarms: {alarms:?}"),
        }
        drop(failure);
    }
}

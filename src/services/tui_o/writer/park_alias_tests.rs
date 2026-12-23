//! A durable empty-to-filled alias can name a parked predecessor, but cannot bypass target checks.

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
use crate::services::tui_o::cutover;
use crate::services::tui_o::writer::activation::ActivationFacts;
use crate::services::tui_o::writer::host::{
    self, Custody, HostIo, HostParts, ManagedWriterHandle, Readiness,
};
use crate::services::tui_o::writer::pieces::UnitDeriver;
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;

const REPLY: &str = "first reply after a parked empty-session alias";

struct AliasIo {
    port: Arc<FakePort>,
    lease: Arc<FakeLease>,
    alarms: Alarms,
    bindings: Arc<FakeBindings>,
    absent: AtomicBool,
    probes: AtomicUsize,
    /// Actor starts: the host asks for one re-post turn per start.
    boots: AtomicUsize,
}

impl HostIo for AliasIo {
    type Port = FakePort;
    type Lease = Arc<FakeLease>;
    type Alarms = Alarms;
    type Bindings = FakeBindings;

    fn port(&self) -> impl Future<Output = Arc<FakePort>> + Send {
        std::future::ready(self.port.clone())
    }

    fn lease(&self) -> Self::Lease {
        self.lease.clone()
    }

    fn alarms(&self) -> Alarms {
        self.alarms.clone()
    }

    fn bindings(&self, _: u64, _: ShadowProvider) -> Arc<FakeBindings> {
        self.bindings.clone()
    }

    fn producer_observation(
        &self,
        _: u64,
        _: ShadowProvider,
    ) -> impl Future<Output = Option<crate::services::tui_o::writer::ProducerObservation>> + Send
    {
        use crate::services::tui_o::writer::{ProducerObservation, ProducerPresence};
        self.probes.fetch_add(1, Ordering::SeqCst);
        std::future::ready(Some(ProducerObservation {
            presence: if self.absent.load(Ordering::SeqCst) {
                ProducerPresence::Absent
            } else {
                ProducerPresence::Unknown
            },
            incarnation: None,
        }))
    }

    fn activation_facts(
        &self,
        _: u64,
        _: ShadowProvider,
    ) -> impl Future<Output = Result<ActivationFacts, String>> + Send {
        std::future::ready(Ok(ActivationFacts::default()))
    }

    fn local_custody(&self, _: u64, _: ShadowProvider) -> Result<Custody, String> {
        Ok(Custody::Free)
    }

    fn intake_busy(&self, _: u64) -> impl Future<Output = bool> + Send {
        std::future::ready(false)
    }

    fn relaying(&self, _: u64) -> bool {
        false
    }

    fn repost(&self, _: u64, _: &Arc<FakePort>) -> Option<host::RepostTurn<Self>> {
        self.boots.fetch_add(1, Ordering::SeqCst);
        None
    }
}

fn aliases(confirmed: bool) -> (Harness, SourceId, SourceId, Arc<FakeBindings>) {
    let (h, path, empty, bindings) = started_empty(b"");
    let filled = named(&empty, "A");
    let mut writer = h.writer();
    let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
    let (mut deriver, mut owed) = (
        UnitDeriver::new(CHANNEL, ShadowProvider::Claude),
        VecDeque::new(),
    );
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    append(
        &path,
        b"{\"type\":\"progress\",\"uuid\":\"alias-retained-evidence\"}\n",
    );
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    if confirmed {
        bindings.commit(resume(2, &empty, &filled));
        sources.follow(&mut writer).unwrap();
    }
    assert!(owed.is_empty() && h.port.posts().is_empty());
    assert_eq!(writer.store().cursors().count(), 1);
    assert!(writer.store().cursor(&empty).is_some());
    assert!(writer.store().cursor(&filled).is_none());
    assert_eq!(
        writer.store().binding_checkpoint().unwrap(),
        Some(if confirmed { 2 } else { 1 })
    );
    drop((sources, writer, deriver, owed));
    (h, empty, filled, bindings)
}

fn retained(h: &Harness, source: &SourceId) -> BTreeMap<PathBuf, Vec<u8>> {
    let base = h._runtime.path().join("o_store").join(CHANNEL.to_string());
    let key = source_key(source);
    let mut files = BTreeMap::new();
    for directory in ["cursor", "spool"] {
        for entry in std::fs::read_dir(base.join(directory)).unwrap() {
            let path = entry.unwrap().path();
            if path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(&key)
            {
                files.insert(path.clone(), std::fs::read(path).unwrap());
            }
        }
    }
    assert!(files.values().any(|bytes| {
        bytes
            .windows(23)
            .any(|part| part == b"alias-retained-evidence")
    }));
    files
}

fn halts(h: &Harness) -> usize {
    h.alarms
        .raised
        .lock()
        .unwrap()
        .iter()
        .filter(|alarm| {
            matches!(
                alarm,
                WriterAlarm::Halted { .. } | WriterAlarm::HaltedMissingSource { .. }
            )
        })
        .count()
}

fn hosted(h: &Harness, io: &Arc<AliasIo>, ready: &Arc<Readiness>) -> ManagedWriterHandle {
    let mut handles = host::start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        || HostParts {
            io: io.clone(),
            runtime_root: Some(h._runtime.path().to_path_buf()),
            gate: h.gate.clone(),
            readiness: ready.clone(),
        },
    );
    assert_eq!(handles.len(), 1);
    handles.pop().unwrap()
}

async fn until(h: &Harness, predicate: impl Fn() -> bool) {
    past(h, 0, predicate).await;
}

/// Polls until `predicate` holds or more than `seen` halts were raised.
async fn past(h: &Harness, seen: usize, predicate: impl Fn() -> bool) {
    for _ in 0..120 {
        if predicate() || halts(h) > seen {
            return;
        }
        polls(1).await;
        tokio::task::yield_now().await;
    }
    assert!(predicate(), "alias host made no progress");
}

#[tokio::test(start_paused = true)]
async fn a_source_cleared_in_after_ready_and_lost_releases_the_absent_claim() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::a_source_cleared_in_after_ready_and_lost_releases_the_absent_claim"
    )) {
        return;
    }
    let (h, empty, filled, bindings) = aliases(true);
    std::fs::remove_file(&empty.path).unwrap();
    let _selected = cutover::test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(CHANNEL);
    let io = Arc::new(AliasIo {
        port: h.port.clone(),
        lease: h.lease.clone(),
        alarms: h.alarms.clone(),
        bindings: bindings.clone(),
        absent: AtomicBool::new(true),
        probes: AtomicUsize::new(0),
        boots: AtomicUsize::new(0),
    });
    let ready = Arc::new(Readiness::default());
    let host = hosted(&h, &io, &ready);
    until(&h, || ready.accepts(CHANNEL)).await;
    assert!(ready.accepts(CHANNEL));
    // The fresh source is opened by a bind the ready actor follows, so no start cursor names it.
    let (path, fresh) = transcript(&empty.path, "b.jsonl", "B", &row("cleared", REPLY));
    bindings.commit(bound(
        3,
        Some(&filled),
        BindingTarget::Source(fresh.clone()),
        BindingCause::Clear,
        None,
    ));
    until(&h, || h.port.posts().len() == 1).await;
    assert_eq!(h.port.posts(), [REPLY]);
    std::fs::remove_file(&path).unwrap();
    until(&h, || false).await;
    past(&h, 1, || !host.live()).await;
    assert!(matches!(
        h.alarms.raised.lock().unwrap().last(),
        Some(WriterAlarm::HaltedMissingSource { source, .. }) if *source == fresh
    ));
    assert_eq!(
        (ready.hosted_by(CHANNEL), io.boots.load(Ordering::SeqCst)),
        (None, 1),
        "an Absent producer's runtime loss returns the claim for sessionless recovery"
    );
    assert_eq!(h.channel().binding_checkpoint().unwrap(), Some(3));
}

#[tokio::test(start_paused = true)]
async fn missing_active_source_without_successor_alarms_then_keeps_claim_quarantined() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::missing_active_source_without_successor_alarms_then_keeps_claim_quarantined"
    )) {
        return;
    }
    let (h, empty, filled, bindings) = aliases(true);
    let _selected = cutover::test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(CHANNEL);
    let io = Arc::new(AliasIo {
        port: h.port.clone(),
        lease: h.lease.clone(),
        alarms: h.alarms.clone(),
        bindings: bindings.clone(),
        absent: AtomicBool::new(false),
        probes: AtomicUsize::new(0),
        boots: AtomicUsize::new(0),
    });
    let (path, fresh) = transcript(&empty.path, "active.jsonl", "B", b"");
    bindings.commit(bound(
        3,
        Some(&filled),
        BindingTarget::Source(fresh),
        BindingCause::Clear,
        None,
    ));
    let ready = Arc::new(Readiness::default());
    let host = hosted(&h, &io, &ready);
    until(&h, || ready.accepts(CHANNEL)).await;
    assert!(ready.accepts(CHANNEL));
    append(&path, &row("initial", REPLY));
    until(&h, || h.port.posts().len() == 1).await;
    assert_eq!(h.port.posts(), [REPLY]);
    let saved = path.with_extension("saved");
    std::fs::rename(&path, &saved).unwrap();
    until(&h, || false).await;
    assert!(matches!(
        h.alarms.raised.lock().unwrap().last(),
        Some(WriterAlarm::HaltedMissingSource { .. })
    ));
    tokio::time::sleep(std::time::Duration::from_secs(920)).await;
    assert!(
        matches!(h.alarms.raised.lock().unwrap().last(), Some(WriterAlarm::Halted { detail }) if detail.contains("missing-source evidence wait cap reached"))
    );
    assert_eq!(*h.lease.unavailable.lock().unwrap(), [CHANNEL]);
    std::fs::rename(&saved, &path).unwrap();
    append(&path, &row("later", "still no proof after quarantine"));
    polls(3).await;
    assert_eq!(h.port.posts(), [REPLY]);
    assert_eq!(io.boots.load(Ordering::SeqCst), 1);
    assert!(!ready.accepts(CHANNEL));
    assert!(host.live());
    host.stop_and_join().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn schema_blocked_quarantine_does_not_emit_a_second_halted_alarm() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::schema_blocked_quarantine_does_not_emit_a_second_halted_alarm"
    )) {
        return;
    }
    let (h, path, _, bindings) = started_empty(b"");
    let _selected = cutover::test_override::force_channels(&[(CHANNEL, ClaudeTui)]);
    let _turn = crate::services::tui_o::turn_mode::TestConfirmation::new(CHANNEL);
    let io = Arc::new(AliasIo {
        port: h.port.clone(),
        lease: h.lease.clone(),
        alarms: h.alarms.clone(),
        bindings,
        absent: AtomicBool::new(false),
        probes: AtomicUsize::new(0),
        boots: AtomicUsize::new(0),
    });
    let ready = Arc::new(Readiness::default());
    let host = hosted(&h, &io, &ready);
    until(&h, || ready.accepts(CHANNEL)).await;
    assert!(ready.accepts(CHANNEL));
    let line = serde_json::json!({
        "type": "assistant", "uuid": "ambiguous", "apiBlockIndex": 0,
        "message": {"id": "ambiguous", "content": [{"type": "text", "text": "a"}, {"type": "image"}]}
    });
    append(&path, format!("{line}\n").as_bytes());
    until(&h, || !h.lease.unavailable.lock().unwrap().is_empty()).await;
    assert_eq!(*h.lease.unavailable.lock().unwrap(), [CHANNEL]);
    let alarms = h.alarms.taken();
    assert!(
        matches!(alarms.as_slice(), [WriterAlarm::SchemaBlocked { .. }]),
        "{alarms:?}"
    );
    host.stop_and_join().await.unwrap();
}

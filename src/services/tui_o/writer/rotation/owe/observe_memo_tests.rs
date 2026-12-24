use super::*;
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, SourceRange};
use crate::services::tui_o::store::spool::Cursor;
use crate::services::tui_o::writer::actor::native_input::Snapshot;
use crate::services::tui_o::writer::input_facts::native::tests::{Fixture, close, queue, user};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use sha2::Digest;

/// The seed authenticated over the transcript's first `through` bytes.
fn seed(f: &Fixture, through: usize) -> Seed {
    let bytes = std::fs::read(&f.binding.source.path).unwrap();
    let hash = hex::encode(sha2::Sha256::digest(&bytes[..through]));
    let reopened = Projection::reopen(f.binding.clone(), through as u64, &hash);
    Seed::new(reopened.unwrap().1)
}

fn whole(f: &Fixture) -> Seed {
    seed(
        f,
        std::fs::metadata(&f.binding.source.path).unwrap().len() as usize,
    )
}

fn fresh(seed: &Seed, registrations: &[Registration], raw: Option<&RawWitness>) -> Analyzed {
    let projection = seed.projection()?;
    let analysis = projection.analyze_closed(registrations, raw)?;
    let receipts = projection.receipts(registrations);
    Ok((
        analysis.evidence,
        analysis.running,
        analysis.barriers,
        receipts,
    ))
}

#[test]
fn a_membership_row_yields_cancellation_or_a_foreign_barrier_only_after_its_receipt() {
    use crate::services::tui_input::human_frame::history::v2::native::Disposition;
    use crate::services::tui_o::writer::input_facts::native::tests::terminal_tests::MARK;

    for closing in [MARK, "another request"] {
        for (body, command) in [
            ("old request", false),
            ("old request ", false),
            ("old request", true),
        ] {
            let f = Fixture::new();
            let ticket = f.register("old", "old request");
            f.history.note_native_any_key("native-b1", &ticket).unwrap();
            f.append(&[
                queue("enqueue", "old request"),
                queue("dequeue", ""),
                user("own", body),
            ]);
            if command {
                f.append(&[serde_json::json!({"type":"attachment","uuid":"extra","attachment":{"type":"queued_command","commandMode":"prompt","origin":{"kind":"human"},"prompt":body}})]);
            }
            f.append(&[user("closing", closing)]);
            let seed = whole(&f);
            let observed = || {
                let regs = f.history.native_classification_registrations().unwrap();
                seed.analyzed(|| &regs, spelled(&regs).map(Arc::from), None)
                    .unwrap()
            };
            let (evidence, _, barriers, receipts) = observed();
            assert!(
                evidence.is_empty() && barriers.is_empty(),
                "{closing:?}, {body:?}"
            );
            if body != "old request" {
                assert!(receipts.is_empty());
                continue;
            }
            assert_eq!(receipts.len(), 1 + usize::from(command));
            assert!(
                receipts
                    .iter()
                    .all(|r| r.identity() == ("native-b1", &ticket))
            );
            f.receipt(&ticket, "own", "old request");
            if command {
                let (evidence, _, barriers, receipts) = observed();
                assert!(evidence.is_empty() && barriers.is_empty());
                let [receipt] = receipts.as_slice() else {
                    panic!("{receipts:?}")
                };
                let (kind, row, range, hash) = receipt.record();
                assert_eq!((kind, row), ("command", "extra"));
                let regs = f.history.native_classification_registrations().unwrap();
                f.history
                    .try_native_receipt(
                        "native-b1",
                        &ticket,
                        (kind, row, range, seed.projection().unwrap().through(), hash),
                        &registrations_fingerprint(&regs).unwrap(),
                    )
                    .unwrap();
            }
            let (evidence, _, barriers, receipts) = observed();
            assert!(receipts.is_empty());
            if closing == MARK {
                assert!(barriers.is_empty());
                assert_eq!(evidence.len(), 1);
                assert_eq!(
                    (&evidence[0].ticket, &evidence[0].disposition),
                    (&ticket, &Disposition::Cancelled)
                );
            } else {
                assert!(evidence.is_empty());
                assert_eq!(barriers.len(), 1);
                assert_eq!(
                    (&barriers[0].ticket, barriers[0].foreign_row.as_str()),
                    (&ticket, "closing")
                );
            }
        }
    }
}

#[test]
fn a_reopened_or_replaced_source_never_answers_from_an_older_memo() {
    let f = Fixture::new();
    let ticket = f.register("ours", "our input");
    let rows = [
        queue("enqueue", "our input"),
        queue("dequeue", ""),
        user("own", "our input"),
        close(),
    ];
    f.append(&rows);
    f.receipt(&ticket, "own", "our input");
    let (channel, path) = (f.binding.channel_id, &f.binding.source.path);
    let open = |native: &mut Option<super::super::NativeSources>, source: &SourceId| {
        let bytes = std::fs::read(path).unwrap();
        let cursor = Cursor {
            source: source.clone(),
            captured_through: bytes.len() as u64,
            prefix_hash: hex::encode(sha2::Sha256::digest(&bytes)),
            retired: false,
            transition_cleanup: None,
        };
        super::super::open_native(native, channel, ShadowProvider::Claude, &cursor).unwrap();
        assert_eq!(native.as_ref().unwrap().seeds[source].reduced(), 0);
    };
    let observe = |native: &Option<super::super::NativeSources>, source: &SourceId| {
        let record = SourceRange {
            source: source.clone(),
            start: 0,
            end: 0,
        };
        let origin = NoticeOrigin {
            record,
            logical_session: "fixture".into(),
            binding_seq: 1,
            execution_nonce: "birth-1".into(),
        };
        let snapshot = Snapshot {
            generation: 1,
            registrations: f
                .history
                .native_classification_registrations()
                .unwrap()
                .into(),
            registry_revisions: Vec::new(),
            has_open_barrier: false,
        };
        let native = native.as_ref().unwrap();
        let observed = native.observe((channel, &[]), source, &origin, snapshot, None);
        (observed.unwrap().0.evidence, native.seeds[source].reduced())
    };
    let old = f.binding.source.clone();
    let mut native = Some(super::super::NativeSources::default());
    open(&mut native, &old);
    let (first, _) = observe(&native, &old);
    assert_eq!((first.len(), observe(&native, &old).1), (1, 1));
    // The same prefix authenticated again starts over, before any new record.
    open(&mut native, &old);
    assert_eq!(observe(&native, &old), (first.clone(), 1));
    // A second link keeps the old inode allocated, so no replacement can be given its number.
    std::fs::hard_link(path, path.with_extension("held")).unwrap();
    for grown in [false, true] {
        let next = path.with_extension("next");
        let mut body = std::fs::read(path).unwrap();
        body.extend(format!("{}\n", close()).bytes().filter(|_| grown));
        std::fs::write(&next, body).unwrap();
        std::fs::rename(&next, path).unwrap();
        let (dev, ino) = file_identity(&std::fs::metadata(path).unwrap());
        let new = SourceId {
            dev,
            ino,
            ..old.clone()
        };
        assert_ne!((new.dev, new.ino), (old.dev, old.ino), "grown={grown}");
        open(&mut native, &new);
        assert_eq!(observe(&native, &new), (Vec::new(), 1), "grown={grown}");
        assert_eq!(observe(&native, &old), (first.clone(), 1), "grown={grown}");
    }
}

/// Idle ticks of one registry generation hash it once; a registration written, or another
/// device set, is a new generation answered at once.
#[test]
fn an_unchanged_registry_generation_is_fingerprinted_once_and_a_new_one_at_once() {
    use super::super::super::super::input_facts::native::registrations_fingerprint;
    use crate::services::tui_input::human_frame::history::v2::native::fingerprints_on_thread;
    let f = Fixture::new();
    f.register("ours", "our input");
    f.append(&[
        queue("enqueue", "our input"),
        queue("dequeue", ""),
        user("own", "our input"),
        close(),
    ]);
    let (channel, source) = (f.binding.channel_id, f.binding.source.clone());
    let bytes = std::fs::read(&source.path).unwrap();
    let cursor = Cursor {
        source: source.clone(),
        captured_through: bytes.len() as u64,
        prefix_hash: hex::encode(sha2::Sha256::digest(&bytes)),
        retired: false,
        transition_cleanup: None,
    };
    let mut native = Some(super::super::NativeSources::default());
    super::super::open_native(&mut native, channel, ShadowProvider::Claude, &cursor).unwrap();
    let native = native.unwrap();
    let origin = NoticeOrigin {
        record: SourceRange {
            source: source.clone(),
            start: 0,
            end: 0,
        },
        logical_session: "fixture".into(),
        binding_seq: 1,
        execution_nonce: "birth-1".into(),
    };
    let revision = std::cell::Cell::new(1);
    let snapshot = || Snapshot {
        generation: 1,
        registrations: f
            .history
            .native_classification_registrations()
            .unwrap()
            .into(),
        registry_revisions: vec![revision.get()],
        has_open_barrier: false,
    };
    let observe = |devices: &[u64]| {
        let observed = native.observe((channel, devices), &source, &origin, snapshot(), None);
        observed.unwrap().0.registrations_fingerprint
    };
    let anchor = |devices: &[u64]| {
        let snapshot = snapshot();
        let revisions = snapshot.registry_revisions.as_slice();
        native.settle_anchors(
            (channel, devices),
            &source,
            (snapshot.registrations, revisions),
        )
    };
    let hashed = fingerprints_on_thread();
    let idle = observe(&[]);
    anchor(&[]);
    for _ in 0..20 {
        assert_eq!(observe(&[]), idle);
        anchor(&[]);
    }
    assert_eq!(
        fingerprints_on_thread() - hashed,
        2,
        "idle ticks hash the generation once for observation and once for anchors"
    );
    let seed = &native.seeds[&source];
    let anchored = (&[1][..], channel, &[][..]);
    let stamp = seed
        .stamp_prepared(Use::Anchored, anchored, Vec::new)
        .unwrap();
    assert!(stamp.spelled.is_none(), "anchors keep no spelling");
    let cached = seed
        .stamp_prepared(Use::Anchored, anchored, || {
            panic!("memo hit prepared registrations")
        })
        .unwrap();
    assert_eq!(cached.fingerprint, stamp.fingerprint);

    f.register("theirs", "their input");
    revision.set(2);
    let hashed = fingerprints_on_thread();
    let written = observe(&[]);
    assert_eq!(observe(&[]), written);
    assert_eq!(
        fingerprints_on_thread() - hashed,
        1,
        "a write is a new generation"
    );
    let mut current = f.history.native_classification_registrations().unwrap();
    current.retain(|r| r.ticket.channel_id == channel && r.matches(&f.binding));
    assert_ne!(written, idle);
    assert_eq!(written, registrations_fingerprint(&current).unwrap());

    let devices = [f.binding.source.dev];
    let hashed = fingerprints_on_thread();
    let moved = observe(&devices);
    assert_eq!(fingerprints_on_thread() - hashed, 1, "another device set");
    (current.iter_mut()).for_each(|r| std::sync::Arc::make_mut(r).devices.extend(devices));
    assert_eq!(moved, registrations_fingerprint(&current).unwrap());
}

#[tokio::test]
async fn an_open_barrier_reuses_only_the_exact_live_source_and_binding_tail() {
    use super::super::{Lookup, Sources};
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_o::writer::actor::native_input::{EvidencePort, NativePort};
    use crate::services::tui_o::writer::binding::{
        BindingCause, BindingEvent, BindingEvents, BindingRecord, BindingTarget, OfferLog,
    };
    use crate::services::tui_o::writer::input_facts::native::Observation;
    use crate::services::tui_o::writer::test_support::{FakeBindings, bound, event};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::watch;

    #[derive(Default)]
    struct Log {
        bindings: FakeBindings,
        reads: AtomicUsize,
    }
    impl BindingEvents for Log {
        fn binding_events_since(
            &self,
            channel: u64,
            after: u64,
        ) -> Result<Vec<BindingEvent>, String> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            self.bindings.binding_events_since(channel, after)
        }

        fn subscribe(&self, channel: u64) -> watch::Receiver<u64> {
            self.bindings.subscribe(channel)
        }
    }

    type Reply<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
    #[derive(Default)]
    struct Waiting(Mutex<Vec<u64>>);
    impl EvidencePort for Waiting {
        fn snapshot(&self, origin: NoticeOrigin) -> Reply<'_, Result<Snapshot, String>> {
            self.0.lock().unwrap().push(origin.binding_seq);
            Box::pin(async {
                Ok(Snapshot {
                    generation: 1,
                    registrations: Default::default(),
                    registry_revisions: vec![1],
                    has_open_barrier: true,
                })
            })
        }

        fn offer(
            &self,
            _: Observation,
            _: Observation,
            _: usize,
            _: NoticeOrigin,
        ) -> Reply<'_, Result<bool, String>> {
            panic!("unexpected offer without evidence")
        }

        fn retry(&self) -> Reply<'_, ()> {
            Box::pin(async {})
        }
    }

    let f = Fixture::new();
    let channel = f.binding.channel_id;
    let source = f.binding.source.clone();
    let path = source.path.with_extension("new");
    std::fs::write(&path, b"").unwrap();
    let replacement = source_id_for("replacement", &path).unwrap();
    let log = Arc::new(Log::default());
    let reads = || log.reads.load(Ordering::Relaxed);
    let commit = |mut event: BindingEvent| {
        event.channel_id = channel;
        log.bindings.commit(event);
    };
    let bind = |seq, target| bound(seq, None, target, BindingCause::Startup, None);
    commit(bind(
        1,
        BindingTarget::Pending {
            payload_session_id: source.session_id.clone(),
            payload_transcript_path: source.path.clone(),
        },
    ));
    commit(event(
        2,
        BindingRecord::Resolved {
            resolves_seq: 1,
            source: source.clone(),
        },
        chrono::Utc::now(),
    ));
    let mut second = bind(3, BindingTarget::Source(source.clone()));
    second.execution_nonce = "other".into();
    commit(second);
    let mut sources =
        Sources::new(channel, ShadowProvider::Claude, log.clone()).with_native_inputs(true);
    let open = |sources: &mut Sources<Log>, source: &SourceId| {
        let capture = super::super::open_native(
            &mut sources.native,
            channel,
            ShadowProvider::Claude,
            &Cursor {
                source: source.clone(),
                captured_through: 0,
                prefix_hash: hex::encode(sha2::Sha256::digest(b"")),
                retired: false,
                transition_cleanup: None,
            },
        )
        .unwrap();
        sources.readers = vec![super::super::Reader::new(source.clone(), Some(capture))];
    };
    open(&mut sources, &source);
    let waiting = Arc::new(Waiting::default());
    let port = NativePort {
        inner: waiting.clone(),
    };
    for _ in 0..5 {
        sources.offer_native(&port).await;
    }
    assert_eq!(
        (reads(), waiting.0.lock().unwrap().clone()),
        (1, vec![1; 5])
    );
    assert!(
        sources.native.as_ref().unwrap().seeds[&source]
            .quiet
            .is_none()
    );
    let mut tick = OfferLog::default();
    let mut record = CapturedRecord {
        start: 7,
        end: 11,
        line: Vec::new(),
    };
    let target = serde_json::json!({"owner":"tmux","execution_nonce":"other"});
    let other = sources
        .native_origin(&mut tick, &source, &record, Lookup::Ticket(&target))
        .unwrap();
    assert_eq!(
        (other.binding_seq, other.record.start, other.record.end),
        (3, 7, 11)
    );
    record.start = 12;
    record.end = 28;
    let first = sources
        .native_origin(&mut tick, &source, &record, Lookup::First)
        .unwrap();
    assert_eq!(
        (first.binding_seq, first.record.start, first.record.end),
        (1, 12, 28)
    );
    let foreign = serde_json::json!({"owner":"foreign","execution_nonce":"other"});
    assert!(
        sources
            .native_origin(&mut tick, &source, &record, Lookup::Ticket(&foreign))
            .is_err()
    );
    assert_eq!(reads(), 1);

    let mut next = bind(4, BindingTarget::Source(replacement.clone()));
    next.tmux_session = "replacement".into();
    commit(next);
    sources.offer_native(&port).await;
    assert_eq!(reads(), 2);
    assert!(
        sources
            .native_origin(&mut tick, &source, &record, Lookup::Latest)
            .is_err()
    );
    open(&mut sources, &replacement);
    sources.offer_native(&port).await;
    assert_eq!(reads(), 3);
    assert_eq!(waiting.0.lock().unwrap().last(), Some(&4));
    log.bindings.notice.send_replace(u64::MAX);
    for _ in 0..2 {
        sources.offer_native(&port).await;
    }
    assert_eq!(reads(), 5);
    log.bindings.notice.send_replace(4);
    log.bindings.fail(Some("unreadable"));
    sources.offer_native(&port).await;
    log.bindings.fail(None);
    sources.offer_native(&port).await;
    assert_eq!(reads(), 7);
    open(&mut sources, &replacement);
    sources.offer_native(&port).await;
    assert_eq!(reads(), 8);
    waiting.0.lock().unwrap().clear();
    sources
        .readers
        .push(super::super::Reader::new(source.clone(), None));
    let mut repeated = bind(5, BindingTarget::Source(source));
    repeated.execution_nonce = "other".into();
    commit(repeated);
    sources.offer_native(&port).await;
    assert_eq!(reads(), 9);
    assert_eq!(waiting.0.lock().unwrap().as_slice(), &[4, 1]);
}

#[tokio::test]
async fn deferred_offer_retry_avoids_reclassifying_five_hundred_rotated_sources() {
    use super::super::super::{Reader, Sources};
    use crate::services::tui_o::writer::actor::native_input::{EvidencePort, NativePort};
    use crate::services::tui_o::writer::binding::{BindingCause, BindingTarget};
    use crate::services::tui_o::writer::input_facts::native::Observation;
    use crate::services::tui_o::writer::test_support::{FakeBindings, bound};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
    use std::task::Poll;
    use std::time::Instant;

    type PortFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

    #[derive(Default)]
    struct Port {
        snapshots: AtomicUsize,
        retries: AtomicUsize,
        custody: AtomicU64,
    }

    impl EvidencePort for Port {
        fn work_stamp(&self) -> Poll<Option<u64>> {
            Poll::Ready(Some(1))
        }

        fn quiet_revisions(&self) -> PortFuture<'_, Option<Vec<u64>>> {
            Box::pin(async { Some(vec![self.custody.load(Relaxed)]) })
        }

        fn snapshot(&self, _: NoticeOrigin) -> PortFuture<'_, Result<Snapshot, String>> {
            Box::pin(async {
                Ok(Snapshot {
                    generation: 1,
                    registrations: Default::default(),
                    registry_revisions: vec![self.custody.load(Relaxed)],
                    has_open_barrier: false,
                })
            })
        }

        fn snapshot_since<'a>(
            &'a self,
            origin: NoticeOrigin,
            _: Option<&'a [u64]>,
        ) -> PortFuture<'a, Result<Option<Snapshot>, String>> {
            self.snapshots.fetch_add(1, Relaxed);
            Box::pin(async move { self.snapshot(origin).await.map(Some) })
        }

        fn offer(
            &self,
            _: Observation,
            _: Observation,
            _: usize,
            _: NoticeOrigin,
        ) -> PortFuture<'_, Result<bool, String>> {
            panic!("retired sources have no evidence to offer")
        }

        fn retry(&self) -> PortFuture<'_, ()> {
            self.retries.fetch_add(1, Relaxed);
            Box::pin(async {})
        }
    }

    const COUNT: usize = 500;
    let bindings = Arc::new(FakeBindings::new());
    let fixture = Fixture::new();
    let provider = ShadowProvider::Claude;
    let channel = fixture.binding.channel_id;
    let mut sources = Sources::new(channel, provider, bindings.clone()).with_native_inputs(true);
    let mut previous = None;
    for i in 0..=COUNT {
        let source = SourceId {
            session_id: format!("rotated-{i}"),
            ..fixture.binding.source.clone()
        };
        let mut event = bound(
            i as u64 + 1,
            previous.as_ref(),
            BindingTarget::Source(source.clone()),
            if i == 0 {
                BindingCause::Startup
            } else {
                BindingCause::Clear
            },
            previous.as_ref(),
        );
        event.channel_id = channel;
        bindings.commit(event);
        if let Some(old) = &previous {
            sources.rotation.successors.insert(
                crate::services::tui_o::store::spool::source_key(old),
                source.clone().into(),
            );
        }
        previous = Some(source.clone());
        if i < COUNT {
            let cursor = Cursor {
                source: source.clone(),
                captured_through: 0,
                prefix_hash: hex::encode(sha2::Sha256::digest([])),
                retired: true,
                transition_cleanup: None,
            };
            sources.native.as_mut().unwrap().defer(&cursor);
            sources.readers.push(Reader::new(source, None));
        }
    }

    assert_eq!(
        (sources.readers.len(), sources.rotation.successors.len()),
        (COUNT, COUNT)
    );
    let observed = Arc::new(Port::default());
    observed.custody.store(1, Relaxed);
    let port = NativePort {
        inner: observed.clone(),
    };
    let retry = Some((1, COUNT as u64 + 1));
    for (pass, stamp, expected) in [
        ("full", None, COUNT),
        ("repeat_full", None, COUNT),
        ("same_retry", retry, 0),
        ("changed_custody", retry, COUNT),
    ] {
        if pass == "changed_custody" {
            observed.custody.store(2, Relaxed);
        }
        let started = Instant::now();
        sources.offer_native_since(&port, stamp).await;
        let snapshots = observed.snapshots.swap(0, Relaxed);
        eprintln!(
            "deferred_offer {pass}: {:?}, snapshots={snapshots}",
            started.elapsed()
        );
        assert_eq!(snapshots, expected, "{pass}");
    }
    assert_eq!(observed.retries.load(Relaxed), 4);
}

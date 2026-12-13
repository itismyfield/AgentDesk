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
    Ok((analysis.evidence, analysis.barriers, receipts))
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
            registrations: f.history.native_classification_registrations().unwrap(),
            receipt_decision: None,
            registry_revisions: Vec::new(),
            has_open_barrier: false,
        };
        let native = native.as_ref().unwrap();
        let observed = native.observe((channel, &[]), source, &origin, snapshot, None, || None);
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
    let snapshot = || Snapshot {
        generation: 1,
        registrations: f.history.native_classification_registrations().unwrap(),
        receipt_decision: None,
        registry_revisions: vec![f.history.native_classification_revision().unwrap()],
        has_open_barrier: false,
    };
    let observe = |devices: &[u64]| {
        let observed = native.observe(
            (channel, devices),
            &source,
            &origin,
            snapshot(),
            None,
            || None,
        );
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
    let stamp = seed.stamp(Use::Anchored, anchored, || &[]).unwrap();
    assert!(stamp.spelled.is_none(), "anchors keep no spelling");
    let cached = seed
        .stamp(Use::Anchored, anchored, || {
            panic!("memo hit prepared registrations")
        })
        .unwrap();
    assert_eq!(cached.fingerprint, stamp.fingerprint);

    f.register("theirs", "their input");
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

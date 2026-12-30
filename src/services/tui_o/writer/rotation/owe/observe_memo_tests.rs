use super::*;
use crate::services::tui_o::shadow::capture::file_identity;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId, SourceRange};
use crate::services::tui_o::store::spool::Cursor;
use crate::services::tui_o::writer::actor::native_input::Snapshot;
use crate::services::tui_o::writer::input_facts::native::tests::{Fixture, close, queue, user};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use sha2::Digest;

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

#[tokio::test]
async fn a_membership_row_yields_cancellation_or_a_foreign_barrier_only_after_its_receipt() {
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
            let observed = async || {
                let regs = f.history.native_classification_registrations().unwrap();
                seed.analyzed(
                    &f.binding.source,
                    regs.clone().into(),
                    spelled(&regs).map(Arc::from),
                    None,
                    || true,
                )
                .await
                .unwrap()
            };
            let (evidence, _, barriers, receipts) = observed().await;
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
                let (evidence, _, barriers, receipts) = observed().await;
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
            let (evidence, _, barriers, receipts) = observed().await;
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

#[tokio::test]
async fn a_reopened_or_replaced_source_never_answers_from_an_older_memo() {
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
    let observe = async |native: &Option<super::super::NativeSources>, source: &SourceId| {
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
        let observed = native
            .observe((channel, &[]), source, &origin, &snapshot, None, |_| true)
            .await;
        (observed.unwrap().0.evidence, native.seeds[source].reduced())
    };
    let old = f.binding.source.clone();
    let mut native = Some(super::super::NativeSources::default());
    open(&mut native, &old);
    let (first, _) = observe(&native, &old).await;
    assert_eq!((first.len(), observe(&native, &old).await.1), (1, 1));
    open(&mut native, &old);
    assert_eq!(observe(&native, &old).await, (first.clone(), 1));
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
        assert_eq!(
            observe(&native, &new).await,
            (Vec::new(), 1),
            "grown={grown}"
        );
        assert_eq!(
            observe(&native, &old).await,
            (first.clone(), 1),
            "grown={grown}"
        );
    }
}

#[tokio::test]
async fn native_observation_reuses_both_views_and_reads_only_the_appended_row() {
    use crate::services::codex::source_io::Watch;
    use crate::services::tui_o::shadow::{CaptureOutcome, SourceAnomalyKind};
    use crate::services::tui_o::writer::input_facts::native::terminal::Tail;
    use std::io::Write;

    let f = Fixture::new();
    let ticket = f.register("ours", "our request");
    f.append(&[user("own", "our request")]);
    f.receipt(&ticket, "own", "our request");
    let source = &f.binding.source;
    let path = &source.path;
    let bytes = std::fs::read(path).unwrap();
    let through = bytes.len() as u64;
    let prefix_hash = hex::encode(sha2::Sha256::digest(&bytes));
    let watch = Watch::start(path);
    let (mut capture, projection) =
        Projection::reopen(f.binding.clone(), through, &prefix_hash).unwrap();
    let mut seed = Seed::new(projection);
    let initial = watch.stats().read_bytes;
    assert!(initial >= through);
    let CaptureOutcome::Batch(empty) = capture.poll_checked(u64::MAX).await else {
        panic!()
    };
    assert!(empty.records.is_empty());
    assert_eq!(watch.stats().read_bytes, initial);

    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    let row = close().to_string();
    file.write_all(row.as_bytes()).unwrap();
    let CaptureOutcome::Batch(partial) = capture.poll_checked(u64::MAX).await else {
        panic!()
    };
    assert!(partial.records.is_empty());
    let regs = f.history.native_classification_registrations().unwrap();
    let raw = RawWitness {
        version: 1,
        tail: Tail {
            through,
            prefix_hash,
            fingerprint: capture.fingerprint().unwrap(),
            digest: blake3::hash(capture.tail()).to_hex().to_string(),
        },
        aborted: false,
        execution_nonce: "birth-1".into(),
        registrations_fingerprint: registrations_fingerprint(&regs).unwrap(),
    };
    let observations = watch.stats().read_bytes;
    assert_eq!(observations - initial, through.min(4096) + row.len() as u64);
    for witness in [None, Some(&raw), None, Some(&raw)] {
        let result = seed
            .analyzed(
                source,
                regs.clone().into(),
                spelled(&regs).map(Arc::from),
                witness,
                || true,
            )
            .await
            .unwrap();
        assert_eq!(result.0, fresh(&seed, &regs, witness).unwrap().0);
    }
    assert_eq!(seed.reduced(), 2);
    assert_eq!(watch.stats().read_bytes, observations);
    file.write_all(b"\n").unwrap();
    let CaptureOutcome::Batch(batch) = capture.poll_checked(u64::MAX).await else {
        panic!()
    };
    assert_eq!(batch.records.len(), 1);
    seed.append(&batch.records[0]);
    let result = seed
        .analyzed(
            source,
            regs.clone().into(),
            spelled(&regs).map(Arc::from),
            None,
            || true,
        )
        .await
        .unwrap();
    assert_eq!(seed.reduced(), 3);
    assert_eq!(result.0, fresh(&whole(&f), &regs, None).unwrap().0);
    let mut changed = std::fs::read(path).unwrap();
    changed[0] = b' ';
    std::fs::write(path, changed).unwrap();
    file.set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    let before = watch.stats().read_bytes;
    let CaptureOutcome::Anomaly(error) = capture.poll_checked(u64::MAX).await else {
        panic!()
    };
    assert_eq!(error.kind, SourceAnomalyKind::PrefixMismatch);
    assert!(watch.stats().read_bytes - before >= through);
}

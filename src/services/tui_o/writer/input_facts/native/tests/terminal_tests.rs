//! Strict interrupt rows, the barrier an earlier reading stored for one, and raw EOF closers.
use super::*;
use crate::services::tui_input::human_frame::history::v2::native::Outcome;
use crate::services::tui_o::shadow::capture::Fingerprint;

pub(crate) const MARK: &str = "[Request interrupted by user]";

pub(crate) fn stop(content: Value) -> Value {
    json!({"type":"user","uuid":"stop","sessionId":"parent","message":{"content":content}})
}

pub(crate) fn owned(f: &Fixture, closer: Value) -> Ticket {
    let ticket = f.register("ours", "our request");
    f.append(&[user("own", "our request"), closer]);
    f.receipt(&ticket, "own", "our request");
    f.history.note_native_any_key("native-b1", &ticket).unwrap();
    ticket
}

/// The prefix analysed with its last `live` rows appended as captured records.
fn projected(f: &Fixture, live: usize) -> Analysis {
    let bytes = std::fs::read(&f.binding.source.path).unwrap();
    let ends = bytes.iter().enumerate().filter(|(_, b)| **b == b'\n');
    let ends: Vec<_> = std::iter::once(0).chain(ends.map(|(i, _)| i + 1)).collect();
    let rows = &ends[ends.len() - 1 - live..];
    let hash = hex::encode(sha2::Sha256::digest(&bytes[..rows[0]]));
    let (_, seed) = Projection::reopen(f.binding.clone(), rows[0] as u64, &hash).unwrap();
    let mut seed = seed.unwrap();
    for row in rows.windows(2) {
        let line = bytes[row[0]..row[1] - 1].to_vec();
        let (start, end) = (row[0] as u64, row[1] as u64);
        let record = crate::services::tui_o::shadow::CapturedRecord { start, end, line };
        seed.append(&record).unwrap();
    }
    let registrations = f.history.native_classification_registrations().unwrap();
    seed.analyze(&registrations).unwrap()
}

/// The barrier the earlier Prompt reading stored for the strict interrupt row, after `edit`.
pub(crate) fn stored(f: &Fixture, ticket: &Ticket, edit: fn(&mut Barrier)) -> (Barrier, String) {
    let bytes = std::fs::read(&f.binding.source.path).unwrap();
    let (own, end) = (
        bytes.iter().position(|b| *b == b'\n').unwrap() + 1,
        bytes.len(),
    );
    let registrations = f.history.native_classification_registrations().unwrap();
    let stamp = registrations_fingerprint(&registrations).unwrap();
    let mut barrier: Barrier = serde_json::from_value(json!({"namespace":"native-b1","ticket":ticket,"membership_range":[0,own],"membership_row":"own","foreign_range":[own,end],"foreign_row":"stop","foreign_hashes":frame_hashes(MARK),"through":end,"registrations_fingerprint":stamp})).unwrap();
    edit(&mut barrier);
    assert!(f.history.record_native_barrier(&barrier).unwrap());
    (barrier, stamp)
}

fn outcome(e: &Evidence) -> Outcome {
    serde_json::from_value(
        json!({"disposition":e.disposition,"range":[e.range.0,e.range.1],"native_proof":e}),
    )
    .unwrap()
}

/// A raw closer witness for `[through, len)` of the fixture file, as the port would issue it.
fn witness(
    f: &Fixture,
    (through, len): (u64, u64),
    stamp: &str,
    aborted: bool,
) -> terminal::RawWitness {
    let (dev, ino) = (f.binding.source.dev, f.binding.source.ino);
    let modified = std::time::SystemTime::UNIX_EPOCH;
    let fingerprint = Fingerprint {
        len,
        dev,
        ino,
        modified,
        change: (0, 0),
    };
    let tail = terminal::Tail {
        through,
        prefix_hash: String::new(),
        fingerprint,
        digest: "0".repeat(64),
    };
    let registrations_fingerprint = stamp.into();
    terminal::RawWitness {
        version: 1,
        tail,
        aborted,
        execution_nonce: "birth-1".into(),
        registrations_fingerprint,
    }
}

#[test]
fn native_8148_terminal_raw_eof_closes_only_the_open_run_at_the_capture_cursor() {
    let f = Fixture::new();
    let ticket = f.register("ours", "our request");
    f.append(&[user("own", "our request")]);
    f.receipt(&ticket, "own", "our request");
    let bytes = std::fs::read(&f.binding.source.path).unwrap();
    let c = bytes.len() as u64;
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let seed = Projection::reopen(f.binding.clone(), c, &hash)
        .unwrap()
        .1
        .unwrap();
    let registrations = f.history.native_classification_registrations().unwrap();
    let stamp = registrations_fingerprint(&registrations).unwrap();
    let witness = |through: u64| witness(&f, (through, c + 40), &stamp, false);
    let raw = witness(c);
    let closed = seed.analyze_closed(&registrations, Some(&raw)).unwrap();
    let [evidence] = closed.evidence.as_slice() else {
        panic!("one result: {closed:?}")
    };
    assert_eq!(evidence.disposition, Disposition::Executed);
    assert_eq!(
        (evidence.closer_range, evidence.raw.as_ref()),
        (Some(raw.range()), Some(&raw))
    );
    let early = seed.analyze_closed(&registrations, Some(&witness(c - 1)));
    assert_eq!(early.unwrap(), seed.analyze(&registrations).unwrap());
    let observed = |raw: &terminal::RawWitness, held: bool| {
        let mut evidence = evidence.clone();
        evidence.raw = Some(raw.clone());
        let observed = Observation {
            devices: Vec::new(),
            binding: f.binding.clone(),
            generation: 1,
            binding_seq: 1,
            revision: 1,
            through: c,
            registrations_fingerprint: stamp.clone(),
            terminal: held.then(|| raw.clone()),
            evidence: vec![evidence.clone()],
            running: Vec::new(),
            receipts: Vec::new(),
        };
        terminal::within(&observed, &evidence)
    };
    assert!(observed(&raw, true) && !observed(&raw, false));
    let forgeries: [fn(&mut terminal::RawWitness); 5] = [
        |r| r.execution_nonce.push('0'),
        |r| r.aborted = true,
        |r| r.tail.fingerprint.ino += 1,
        |r| r.tail.fingerprint.len += 1,
        |r| r.registrations_fingerprint.push('0'),
    ];
    for forge in forgeries {
        let mut forged = raw.clone();
        forge(&mut forged);
        assert!(!observed(&forged, true), "{forged:?}");
    }
    f.append(&[close()]);
    let bytes = std::fs::read(&f.binding.source.path).unwrap();
    let hash = hex::encode(sha2::Sha256::digest(&bytes));
    let at = bytes.len() as u64;
    let seed = Projection::reopen(f.binding.clone(), at, &hash)
        .unwrap()
        .1
        .unwrap();
    let late = seed
        .analyze_closed(&registrations, Some(&witness(at)))
        .unwrap();
    assert_eq!(
        late,
        seed.analyze(&registrations).unwrap(),
        "a closed run takes no second closer"
    );
}

const WRAPPED: &str =
    "<pasted_content id=\"abcd\">\n[User: ann] our original\n</pasted_content id=\"abcd\">";

// The indexed fold on the shapes its lookups shortcut; `Fixture::read` compares each result
// with the linear reference fold.
#[test]
fn native_8385_indexed_fold_matches_the_linear_reference_fold() {
    let withdrawn = (Disposition::WithdrawnNotExecuted, None);
    let executed = |run| (Disposition::Executed, Some(run));
    let cases = [
        (
            "one input carrying two hashes counts once",
            vec!["[User: ann] our original"],
            vec![queue("enqueue", WRAPPED), queue("remove", WRAPPED)],
            vec![withdrawn.clone()],
        ),
        (
            "a removed input still keeps a later twin from claiming its ticket",
            vec!["again"],
            vec![
                queue("enqueue", "again"),
                queue("remove", "again"),
                user("tui", "again"),
                close(),
            ],
            vec![withdrawn.clone()],
        ),
        (
            "dequeue skips the absorbed input and keeps fifo order",
            vec!["first", "second", "third"],
            vec![
                user("ext", "external"),
                queue("enqueue", "first"),
                queue("enqueue", "second"),
                queue("enqueue", "third"),
                absorbed("second"),
                close(),
                queue("dequeue", ""),
                user("u1", "first"),
                close(),
                queue("dequeue", ""),
                user("u3", "third"),
                close(),
            ],
            vec![executed("u1"), executed("ext"), executed("u3")],
        ),
    ];
    for (case, bodies, rows, expected) in cases {
        let f = Fixture::new();
        let tickets: Vec<_> = bodies
            .iter()
            .enumerate()
            .map(|(i, body)| f.register(&format!("index-{i}"), body))
            .collect();
        f.append(&rows);
        let proof = f.read();
        let actual: Vec<_> = tickets
            .iter()
            .map(|ticket| {
                let found = proof.iter().find(|p| p.ticket == *ticket)?;
                let run = found.run.as_ref().and_then(|run| run.native_id.as_deref());
                Some((found.disposition.clone(), run))
            })
            .collect();
        let expected: Vec<_> = expected.into_iter().map(Some).collect();
        assert_eq!(actual, expected, "{case}");
    }
}

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::TimeZone;

use super::observe::{FileSeen, Observation, Present};
use super::*;

const CHANNEL: u64 = 7;
const PANE: &str = "AgentDesk-claude-e2e";
/// Old sources `0..OLD`; source `OLD` is current.
const OLD: u64 = 59;
const LEGACY: [u64; 3] = [30, 31, 32];
const MISSING: u64 = 50;
const GC_ONLY_SUCCESSOR: u64 = 41;
const OPEN_FD: [u64; 2] = [57, 58];

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

/// Both probes and the witness age are judged against these, well past every mtime.
const FIRST_PROBE: u64 = 2_000_000;

fn source(n: u64) -> SourceId {
    SourceId {
        session_id: format!("session-{n}"),
        path: format!("/o/session-{n}.jsonl").into(),
        dev: 1,
        ino: 1000 + n,
    }
}

fn key(n: u64) -> String {
    source_key(&source(n))
}

fn len(n: u64) -> u64 {
    100 + n
}

fn cursor(n: u64) -> Cursor {
    Cursor {
        source: source(n),
        captured_through: len(n),
        prefix_hash: format!("{n:064x}"),
        retired: false,
        transition_cleanup: None,
    }
}

fn fingerprint(n: u64) -> Fingerprint {
    Fingerprint {
        len: len(n),
        dev: 1,
        ino: 1000 + n,
        modified: at(1_000_000 + n),
        change: (1_000_000 + n as i64, 0),
    }
}

fn present(n: u64) -> FileSeen {
    FileSeen::Present(Present {
        fingerprint: fingerprint(n),
        same_file: true,
        prefix_matches: true,
        whole_tail: true,
        steady: true,
    })
}

fn seen(cursor: &Cursor, secs: u64, file: FileSeen) -> Observation {
    Observation {
        source: cursor.source.clone(),
        through: cursor.captured_through,
        prefix_hash: cursor.prefix_hash.clone(),
        at: at(secs),
        file,
    }
}

fn witness(cursor: &Cursor, n: u64) -> CleanupWitness {
    CleanupWitness {
        source: cursor.source.clone(),
        captured_through: cursor.captured_through,
        prefix_hash: cursor.prefix_hash.clone(),
        fingerprint: fingerprint(n),
        observed_at: at(FIRST_PROBE - 3600),
    }
}

fn hop_seq(n: u64) -> u64 {
    n + 2
}

/// Fan-in where a resume skipped a source; every other hop moves to the next source.
fn successor_of(n: u64) -> u64 {
    match n {
        19 | 44 => n + 2,
        _ => n + 1,
    }
}

fn ended() -> ExecutionEnd {
    ExecutionEnd {
        host: "mac-book".into(),
        pane: PANE.into(),
        first_seq: 1,
        last_seq: hop_seq(OLD),
        basis:
            "tmux server for the pane was killed before the herdr switch; no claude process left"
                .into(),
    }
}

struct Fixture {
    snapshot: Snapshot,
    request: Request,
}

impl Fixture {
    /// 59 unproven old hops of one pane, each drained, quiet and covered by the termination.
    fn synthetic() -> Self {
        let mut rotation = Rotation::default();
        let mut sources = BTreeMap::new();
        let mut legacy = BTreeMap::new();
        for n in 0..OLD {
            let legacy_hop = LEGACY.contains(&n);
            let next = Successor {
                source: source(successor_of(n)),
                seq: (!legacy_hop).then_some(hop_seq(n)),
                tmux_session: (!legacy_hop).then(|| PANE.to_string()),
                drain_to: (n % 2 == 0 && !legacy_hop).then_some(len(n)),
                proof: None,
            };
            rotation.successors.insert(key(n), next);
            if legacy_hop {
                legacy.insert(key(n), vec![(hop_seq(n), PANE.to_string())]);
            }
        }
        for n in 0..=OLD {
            let cursor = cursor(n);
            let file = || {
                if n == MISSING {
                    FileSeen::Missing
                } else {
                    present(n)
                }
            };
            let open = OPEN_FD.contains(&n);
            let reader = ReaderView {
                capture: open.then_some((len(n), len(n))),
                pending_batch: false,
                drain_to: (n == 58).then_some(len(n)),
                captured_any: n != GC_ONLY_SUCCESSOR,
            };
            let facts = SourceFacts {
                reader: Some(reader),
                gc_logged: n == GC_ONLY_SUCCESSOR,
                witness: Some(witness(&cursor, n)),
                earlier: Some(seen(&cursor, FIRST_PROBE, file())),
                later: Some(seen(&cursor, FIRST_PROBE + 11, file())),
            };
            sources.insert(key(n), facts);
        }
        let snapshot = Snapshot {
            reading: 0,
            codex: None,
            channel: CHANNEL,
            provider: ShadowProvider::Claude,
            home: Home::Settled,
            rotation,
            cursors: (0..=OLD).map(cursor).collect(),
            pinned: Ok(Some(source(OLD))),
            execution: Ok(vec![source(OLD)]),
            sources,
            legacy_hops: Ok(legacy),
            obligations: Ok(Obligations::default()),
        };
        let request = Request {
            channel: CHANNEL,
            cutoff: hop_seq(OLD),
            job_id: "hrot-e2e-1".into(),
            operator: "operator".into(),
            at: chrono::Utc.timestamp_opt(2_000_100, 0).unwrap(),
            reason: "herdr transition of the e2e channel".into(),
            termination: Some(Termination::Confirmed(ended())),
        };
        Self { snapshot, request }
    }

    fn facts(&mut self, n: u64) -> &mut SourceFacts {
        self.snapshot.sources.get_mut(&key(n)).unwrap()
    }

    fn reader(&mut self, n: u64) -> &mut ReaderView {
        self.facts(n).reader.as_mut().unwrap()
    }

    fn later(&mut self, n: u64) -> &mut Observation {
        self.facts(n).later.as_mut().unwrap()
    }

    fn later_present(&mut self, n: u64) -> &mut Present {
        present_mut(self.later(n))
    }

    fn cursor(&mut self, n: u64) -> &mut Cursor {
        (self.snapshot.cursors.iter_mut())
            .find(|cursor| cursor.source == source(n))
            .unwrap()
    }

    fn judge(&self) -> Judgment {
        judge(&self.snapshot, &self.request)
    }
}

fn present_mut(seen: &mut Observation) -> &mut Present {
    match &mut seen.file {
        FileSeen::Present(present) => present,
        other => panic!("probed as {other:?}"),
    }
}

fn verdict(judgment: &Judgment, n: u64) -> &Verdict {
    let hop = judgment.hops.iter().find(|hop| hop.key == key(n));
    &hop.unwrap().verdict
}

/// The hop `n` gets `expected` while every other hop stays eligible.
fn only(fixture: Fixture, n: u64, expected: Verdict) {
    let judgment = fixture.judge();
    assert_eq!(judgment.hops.len(), OLD as usize);
    for hop in &judgment.hops {
        if hop.key == key(n) {
            assert_eq!(hop.verdict, expected, "hop {n}");
        } else {
            assert!(matches!(hop.verdict, Verdict::Eligible(_)), "{hop:?}");
        }
    }
}

/// Every hop gets `expected`.
fn all(fixture: Fixture, expected: Verdict) {
    let judgment = fixture.judge();
    assert_eq!(judgment.hops.len(), OLD as usize);
    for hop in &judgment.hops {
        assert_eq!(hop.verdict, expected, "{}", hop.key);
    }
    assert_eq!(judgment.summary.eligible, 0);
}

fn refused(refusal: Refusal) -> Verdict {
    Verdict::Refused(refusal)
}

fn unknown(reason: Unclear) -> Verdict {
    Verdict::Unknown(reason)
}

#[cfg(unix)]
mod operations_shape {
    //! The measured e2e channel: 59 unproven hops of one pane, all files at their end, no reader FD,
    //! a witness each, and the oldest an init source without a cursor file.

    use sha2::{Digest, Sha256};

    use super::*;
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_o::shadow::capture::SourceCapture;
    use crate::services::tui_o::shadow::{CaptureOutcome, CaptureSource};
    use crate::services::tui_o::store::rotation::{Boundary, SourceLink};
    use crate::services::tui_o::store::{
        CURSOR_DIR, ChannelStore, InitSource, Initialized, OStore, STORE_DIR_NAME, StoreConfig,
    };

    fn hop_seqs() -> Vec<u64> {
        let (unknown, resume) = ([2, 4], [20, 46]);
        let startup = (5..=18).chain(21..=45).chain(47..=62);
        let mut seqs: Vec<u64> = unknown.into_iter().chain(resume).chain(startup).collect();
        seqs.sort_unstable();
        seqs
    }
}

#[path = "transition_scope_tests.rs"]
mod scope_tests;

fn codex_retention_fixture() -> Fixture {
    use crate::services::tui_o::writer::codex_snapshot::{
        HostPath, Observation, Snapshot as CodexSnapshot, Target,
    };
    use crate::services::tui_prompt_dedupe::binding_context::BindingContext;
    let mut fixture = Fixture::synthetic();
    fixture.snapshot.provider = ShadowProvider::Codex;
    let nonce = "11111111111111111111111111111111".to_string();
    let current = CodexSnapshot {
        target: Target {
            channel: CHANNEL,
            tmux: PANE.into(),
            nonce: nonce.clone(),
            host: "mac-book".into(),
            owner_runtime_root: "/runtime".into(),
            host_path: HostPath::Legacy,
        },
        context: BindingContext {
            schema: 1,
            provider: "codex".into(),
            created_at: fixture.request.at,
            execution_nonce: nonce,
            tmux_session: PANE.into(),
            channel_id: Some(CHANNEL),
            owner_runtime_root: "/runtime".into(),
            host: Some("mac-book".into()),
            expected_native_session_id: None,
            launch_mode: "fresh".into(),
            provider_root: Some("/o".into()),
            first_prompt_digest: None,
            source_policy: Some("shadow".into()),
            resume_start: None,
        },
        current: source(OLD),
        held: vec![source(OLD)],
        tail: 1000,
        log_digest: "full-strict-log".into(),
        census_digest: "complete-census".into(),
        panes: vec![],
    };
    fixture.snapshot.codex = Some(Observation::Complete(Box::new(current)));
    let observation = scope::codex::identity(fixture.snapshot.codex.as_ref().unwrap()).unwrap();
    fixture.request.termination = Some(Termination::Retention(Box::new(RetentionClaimV1 {
        version: 1,
        provider: ShadowProvider::Codex,
        channel: CHANNEL,
        old: source(0),
        hop_seq: hop_seq(0),
        binding_seq: 1,
        binder_seq: 1,
        binder_nonce: "22222222222222222222222222222222".into(),
        successor: source(1),
        observation,
        basis: RetentionBasisV1::SamePane,
        end: ExecutionEnd {
            host: "mac-book".into(),
            pane: PANE.into(),
            first_seq: hop_seq(0),
            last_seq: hop_seq(0),
            basis: "old nonce superseded".into(),
        },
    })));
    fixture
}

#[test]
fn codex_retention_consumer_requires_complete_source_specific_claim_and_existing_owed_gates() {
    use crate::services::tui_o::writer::codex_snapshot::Observation;
    let mut fixture = codex_retention_fixture();
    assert!(matches!(verdict(&fixture.judge(), 0), Verdict::Eligible(_)));
    assert!(matches!(
        verdict(&fixture.judge(), 1),
        Verdict::Unknown(Unclear::TerminationIncomplete)
    ));
    fixture.snapshot.obligations.as_mut().unwrap().owed = 1;
    assert_eq!(
        verdict(&fixture.judge(), 0),
        &Verdict::Refused(Refusal::OutputOwed(Owed::Queue))
    );
    fixture.snapshot.obligations.as_mut().unwrap().owed = 0;
    fixture.snapshot.codex = Some(Observation::Unknown("incomplete census".into()));
    assert!(matches!(
        verdict(&fixture.judge(), 0),
        Verdict::Unknown(Unclear::TerminationUnread(_))
    ));
    fixture.request.termination = None;
    assert_eq!(
        verdict(&fixture.judge(), 0),
        &Verdict::Refused(Refusal::CodexDeferred)
    );
}

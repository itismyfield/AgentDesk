//! An operator's transition cleanup sent to a running actor through its run's mailbox, over a
//! real store, real readers and the actor's own loop.

use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, TimeDelta, Utc};

use super::*;
use crate::services::tui_o::writer::ReaderConfig;
use crate::services::tui_o::writer::test_support::transition::*;
use crate::services::tui_o::writer::transition_cleanup::{Request, Termination, Verdict};
use crate::services::tui_o::writer::transition_port::{Context, Operation, ScopeDigest};

fn grown(harness: &Harness) -> Vec<WriterAlarm> {
    harness.alarms.taken().into_iter().filter(grew).collect()
}

/// Moves paused time on by `count` polls by hand, as a probe worker still running holds it.
async fn steps(count: u32) {
    for _ in 0..count {
        tokio::time::advance(POLL_INTERVAL).await;
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    }
}

/// Clears the hold on the probe workers however the test ends.
struct Release(Arc<AtomicBool>);

impl Drop for Release {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

#[test]
fn transition_sweep_skips_settled_hops_with_linear_cursor_hashes() {
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicUsize;
    use std::time::SystemTime;
    use tracing_subscriber::prelude::*;

    use crate::services::tui_o::shadow::capture::Fingerprint;
    use crate::services::tui_o::store::spool::{
        Cursor, ExecutionEnd, TransitionCleanup, VerifiedEnd, source_key_input,
    };
    use crate::services::tui_o::writer::rotation::RETIRE_QUIET;
    use crate::services::tui_o::writer::transition_cleanup::observe::{
        FileSeen, Observation, Present,
    };
    use crate::services::tui_o::writer::transition_cleanup::{
        Home, ReaderView, Refusal, Snapshot, SourceFacts, judge,
    };

    const COUNT: u64 = 500;
    let source = |n: u64| SourceId {
        session_id: format!("transition-{n}"),
        path: format!("transition-{n}.jsonl").into(),
        dev: 1,
        ino: n + 1,
    };
    let current = source(COUNT);
    let captured_successor = source(COUNT - 1);
    let ended = ExecutionEnd {
        host: "test-host".into(),
        pane: "test-pane".into(),
        first_seq: 1,
        last_seq: COUNT,
        basis: "confirmed prior execution end".into(),
    };
    let request = Request {
        channel: 7,
        cutoff: COUNT,
        job_id: "test-cleanup".into(),
        operator: "test-operator".into(),
        at: Utc::now(),
        reason: "test-retention".into(),
        termination: Some(Termination::Confirmed(ended.clone())),
    };
    let mut snapshot = Snapshot {
        channel: request.channel,
        provider: ShadowProvider::Claude,
        codex: None,
        reading: 0,
        home: Home::Settled,
        rotation: Rotation::default(),
        cursors: BTreeMap::new(),
        pinned: Ok(Some(current.clone())),
        execution: Ok(vec![current.clone()]),
        facts_by_identity: BTreeMap::new(),
        legacy_hops: Ok(BTreeMap::new()),
        obligations: Ok(Default::default()),
    };
    let mut expected_candidates = BTreeMap::new();
    for n in 0..COUNT {
        let mut cursor = Cursor::initial(source(n));
        cursor.retired = n % 4 >= 2;
        let key = source_key(&cursor.source);
        let seq = n + 1;
        snapshot.rotation.successors.insert(
            key.clone(),
            Successor {
                seq: Some(seq),
                tmux_session: Some(ended.pane.clone()),
                proof: (n % 2 == 1).then_some(seq),
                ..Successor::from(if cursor.source == captured_successor {
                    current.clone()
                } else {
                    captured_successor.clone()
                })
            },
        );
        let mut facts = SourceFacts {
            gc_logged: cursor.source == captured_successor,
            ..SourceFacts::default()
        };
        if n % 4 == 0 || n == 2 {
            let fingerprint = Fingerprint {
                len: cursor.captured_through,
                dev: cursor.source.dev,
                ino: cursor.source.ino,
                modified: SystemTime::UNIX_EPOCH,
                change: (0, 0),
            };
            let earlier = Observation {
                source: cursor.source.clone(),
                through: cursor.captured_through,
                prefix_hash: cursor.prefix_hash.clone(),
                at: fingerprint.modified,
                file: FileSeen::Present(Present {
                    fingerprint: fingerprint.clone(),
                    same_file: true,
                    prefix_matches: true,
                    whole_tail: true,
                    steady: true,
                }),
            };
            let later = Observation {
                at: earlier.at + RETIRE_QUIET,
                ..earlier.clone()
            };
            facts.earlier = Some(earlier);
            facts.later = Some(later);
            facts.reader = Some(ReaderView {
                capture: None,
                pending_batch: false,
                drain_to: None,
                captured_any: false,
            });
            if n == 2 {
                cursor.transition_cleanup = Some(TransitionCleanup {
                    job_id: request.job_id.clone(),
                    operator: request.operator.clone(),
                    at: request.at,
                    reason: request.reason.clone(),
                    cutoff: COUNT,
                    hop_seq: seq,
                    verified: VerifiedEnd {
                        offset: cursor.captured_through,
                        prefix_hash: cursor.prefix_hash.clone(),
                        fingerprint,
                    },
                    ended: ended.clone(),
                    retention: None,
                });
            } else {
                expected_candidates.insert(key.clone(), cursor.source.clone());
            }
        }
        snapshot
            .facts_by_identity
            .insert(source_key_input(&cursor.source), facts);
        snapshot.cursors.insert(key, cursor);
    }

    struct HashCalls(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for HashCalls {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            _: &tracing::span::Id,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if attrs.metadata().name() == "source_key"
                && attrs.metadata().target().ends_with("::tui_o::store::spool")
            {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    let hashes = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(HashCalls(hashes.clone()));
    let judgment = tracing::subscriber::with_default(subscriber, || {
        let _ = source_key(&current);
        assert_eq!(hashes.swap(0, Ordering::Relaxed), 1);
        judge(&snapshot, &request)
    });
    let hash_calls = hashes.load(Ordering::Relaxed);
    let candidates = snapshot.candidates();
    let count = COUNT as usize / 4;
    assert_eq!(judgment.hops.len(), COUNT as usize);
    assert_eq!(judgment.summary.unsettled, 2 * count);
    assert_eq!(judgment.summary.eligible, count);
    assert_eq!(judgment.summary.refused, count);
    assert_eq!(judgment.summary.not_target, 2 * count - 1);
    assert_eq!(judgment.summary.already_done, 1);
    assert_eq!(judgment.summary.unknown, 0);
    for hop in judgment.hops {
        match hop.hop_seq.unwrap() - 1 {
            2 => assert_eq!(hop.verdict, Verdict::AlreadyDone),
            n if n % 4 == 0 => assert!(matches!(hop.verdict, Verdict::Eligible(_))),
            n if n % 4 == 1 => assert_eq!(hop.verdict, Verdict::Refused(Refusal::Proven)),
            _ => assert_eq!(hop.verdict, Verdict::NotTarget),
        }
    }
    let actual_count = candidates.len();
    let actual_candidates: BTreeMap<_, _> = candidates
        .into_iter()
        .map(|candidate| {
            assert_eq!(candidate.pane.as_deref(), Some(ended.pane.as_str()));
            (candidate.key, candidate.source)
        })
        .collect();
    assert!(
        hash_calls <= COUNT as usize
            && actual_count == count
            && actual_candidates == expected_candidates,
        "judge hashed {hash_calls} keys for {COUNT} cursors; sweep kept {actual_count} hops, expected {count} eligible candidates",
    );
}

#[path = "transition_actor_ba_tests.rs"]
mod ba;

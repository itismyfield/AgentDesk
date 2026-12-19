use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use sqlx::PgPool;

use super::admission_tests::{BOT, admit_on, sidecar};
use super::repost_probe::absent_evidence;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::repost::dispatch::{Admission, DispatchPermit, RepostWriter};
use crate::services::tui_o::repost::identity::PieceKey;
use crate::services::tui_o::repost::io::probe::evidence::{
    EvidenceScope, NotFoundEvidence, RunScope,
};
use crate::services::tui_o::repost::o_piece_attempts::{AttemptResult, attempts};
use crate::services::tui_o::repost::o_piece_delivery::load;
use crate::services::tui_o::repost::runner::{DispatchIntent, Runner};
use crate::services::tui_o::repost::send::DispatchReport;

/// Holds the lease while alive; the writer's `held` counts live holds.
#[derive(Debug)]
struct TestLease(Arc<AtomicUsize>);

impl Drop for TestLease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A writer whose ledger is a list: Prepared entries and the reports that ended them.
struct TestWriter {
    gate: Arc<OwnershipGate>,
    guard: Result<(), String>,
    lease_busy: bool,
    held: Arc<AtomicUsize>,
    live: Arc<AtomicBool>,
    /// `(epoch, slot)` of every Prepared appended.
    prepared: Arc<StdMutex<Vec<(u64, u8)>>>,
    records: Vec<DispatchReport>,
}

impl TestWriter {
    fn new() -> Self {
        let gate = Arc::new(OwnershipGate::default());
        gate.acquired();
        Self {
            gate,
            guard: Ok(()),
            lease_busy: false,
            held: Arc::default(),
            live: Arc::new(AtomicBool::new(true)),
            prepared: Arc::default(),
            records: Vec::new(),
        }
    }

    fn prepared(&self) -> Vec<(u64, u8)> {
        self.prepared.lock().unwrap().clone()
    }

    fn open(&self) -> usize {
        self.prepared().len() - self.records.len()
    }
}

impl RepostWriter for TestWriter {
    type Lease = TestLease;

    fn settle_open(&mut self) -> impl Future<Output = bool> + Send {
        let settled = self.open() == 0;
        async move { settled }
    }

    fn guard(&self) -> Result<(), String> {
        self.guard.clone()
    }

    fn try_lease(&self) -> Option<TestLease> {
        if self.lease_busy {
            return None;
        }
        self.held.fetch_add(1, Ordering::SeqCst);
        Some(TestLease(Arc::clone(&self.held)))
    }

    fn gate(&self) -> Arc<OwnershipGate> {
        Arc::clone(&self.gate)
    }

    fn live(&self) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let live = Arc::clone(&self.live);
        Arc::new(move || live.load(Ordering::SeqCst))
    }

    fn prepare(&mut self, epoch: u64, permit: &DispatchPermit) -> Result<(), String> {
        self.prepared
            .lock()
            .unwrap()
            .push((epoch, permit.slot_for_test()));
        Ok(())
    }

    fn record(&mut self, report: &DispatchReport) -> impl Future<Output = ()> + Send {
        self.records.push(report.clone());
        async {}
    }
}

fn holder(name: &str) -> RunScope {
    RunScope {
        holder: name.into(),
        run: format!("run-{name}"),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}

fn runner(pool: &PgPool, run: &RunScope) -> Runner {
    Runner::new(pool.clone(), BOT, run.clone())
}

/// Fresh absence evidence of `key` as `run` would gather it now.
async fn evidence(pool: &PgPool, key: &PieceKey, run: &RunScope) -> Box<NotFoundEvidence> {
    let row = load(pool, key).await.unwrap().unwrap();
    let spent = attempts(pool, key).await.unwrap();
    let scope = EvidenceScope::of(&row, &spent, run).unwrap();
    Box::new(absent_evidence(scope, run.clone()))
}

async fn slots(pool: &PgPool, key: &PieceKey) -> Vec<(u8, Option<AttemptResult>)> {
    let rows = attempts(pool, key).await.unwrap();
    rows.iter().map(|row| (row.slot, row.result)).collect()
}

#[tokio::test]
async fn f5_t01_lost_commit_reply_never_recreates_a_permit_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let key = admit_on(&pool, &mut sidecar(&dir), &[(3, "t01-lost")], "piece").await[0].clone();
    let run = holder("a");
    let mut runner = runner(&pool, &run);
    let mut writer = TestWriter::new();
    let kept = evidence(&pool, &key, &run).await;
    let evidence = evidence(&pool, &key, &run).await;
    let intent = DispatchIntent::Auto(evidence);
    let first = runner.try_next_dispatch(&mut writer, intent);
    // The committed grant's answer is lost with its permit.
    assert!(matches!(first.await.unwrap(), Admission::Granted { .. }));
    let again = DispatchIntent::Auto(kept);
    let second = runner.try_next_dispatch(&mut writer, again);
    // The evidence is refused as stale, before any grant could find the slot open.
    let second = second.await.unwrap();
    assert!(matches!(second, Admission::ObserveOnly), "{second:?}");
    assert_eq!(slots(&pool, &key).await.len(), 2);
    assert_eq!(writer.held.load(Ordering::SeqCst), 0);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn i9743_probe_recovers_unique_trimmed_echo_and_leaves_rivals_unclaimed_pg() {
    use super::admission_tests::CHANNEL;
    use super::repost_probe_support::{Fake, message};
    use crate::services::tui_o::repost::io::probe::evidence::FIRST_PASS_AFTER;
    use crate::services::tui_o::repost::runner::Tick;

    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let mut log = sidecar(&dir);
    for (serial, native, payload) in [
        (3, "unique", "  - item\n"),
        (4, "left", "  ok"),
        (5, "right", "ok"),
        (6, "edited", "  original\n"),
    ] {
        admit_on(&pool, &mut log, &[(serial, native)], payload).await;
    }
    let observed = |id, text: &str| {
        let mut seen = message(id, BOT, text);
        seen.channel_id = CHANNEL;
        seen
    };
    let mut reader = Fake::with([
        observed(101, "- item"),
        observed(102, "ok"),
        observed(103, "edited"),
    ]);
    reader.singles.insert(103, Some(observed(103, "original")));
    let mut runner = runner(&pool, &holder("a"));
    let settled = tokio::time::Instant::now() - FIRST_PASS_AFTER;
    let Tick::Ran(report) = runner
        .tick_for_test(CHANNEL, &reader, &[103], settled)
        .await
        .unwrap();
    pool.close().await;
    db.drop().await;
    let mut ids: Vec<_> = report.recorded.into_iter().map(|(id, _)| id).collect();
    ids.sort_unstable();
    assert_eq!(ids, [101, 103]);
}

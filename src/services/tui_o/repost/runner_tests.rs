use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use sqlx::PgPool;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::admission_tests::{BOT, CHANNEL, admit_on, next_grant, send_uncertain, sidecar};
use super::repost_probe::{Fake, absent_evidence};
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::ownership::OwnershipGate;
use crate::services::tui_o::repost::admission::{ApprovedRejected, PriorBudget};
use crate::services::tui_o::repost::dispatch::{
    Admission, DispatchEnd, DispatchPermit, GuardReason, RepostWriter, start,
};
use crate::services::tui_o::repost::identity::{PieceKey, marker};
use crate::services::tui_o::repost::io::probe::evidence::{
    EvidenceScope, NotFoundEvidence, RunScope,
};
use crate::services::tui_o::repost::io::probe::matcher::ObservedMessage;
use crate::services::tui_o::repost::o_piece_attempts::{
    AttemptResult, GrantOutcome, Intent, attempts,
};
use crate::services::tui_o::repost::o_piece_delivery::{Failure, load};
use crate::services::tui_o::repost::runner::{
    ApprovalCheck, DispatchIntent, Runner, Tick, TurnStep, turn_step,
};
use crate::services::tui_o::repost::send::{
    AttemptGuard, BoundedTransport, CreatedMessage, DispatchReport, RepostEnvelope, RepostIds,
    WireOutcome, hand_over,
};
use crate::services::tui_o::shadow::{ShadowProvider, UnitKey, UnitKind};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// Created, keeping the footer, so the response is the receipt.
    Created,
    Uncertain,
    /// One 429, then waits for `release` before asking again.
    ThrottledThenWait,
    /// Waits for `release`, then created.
    Hang,
}

/// `(epoch, slot)` of the Prepared entries a writer holds.
type Prepared = Vec<(u64, u8)>;

/// A transport that counts POSTs through the real guard and notes what its first poll saw.
struct Wire {
    answer: Answer,
    posts: Arc<AtomicUsize>,
    release: Arc<Notify>,
    prepared: Arc<StdMutex<Vec<(u64, u8)>>>,
    /// The writer's Prepared entries as each request's first poll found them.
    first_polls: Arc<StdMutex<Vec<Prepared>>>,
    /// Requests whose future was dropped, finished or not.
    dropped: Arc<AtomicUsize>,
}

/// Counts its request as gone when the request's future is dropped.
struct Gone(Arc<AtomicUsize>);

impl Drop for Gone {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl Wire {
    fn new(answer: Answer, writer: &TestWriter) -> Self {
        Self {
            answer,
            posts: Arc::default(),
            release: Arc::new(Notify::new()),
            prepared: Arc::clone(&writer.prepared),
            first_polls: Arc::default(),
            dropped: Arc::default(),
        }
    }

    fn posts(&self) -> usize {
        self.posts.load(Ordering::SeqCst)
    }
}

impl BoundedTransport for Wire {
    fn create(
        &self,
        envelope: &RepostEnvelope,
        guard: AttemptGuard,
    ) -> impl Future<Output = WireOutcome> + Send + 'static {
        let (answer, posts, release) = (
            self.answer,
            Arc::clone(&self.posts),
            Arc::clone(&self.release),
        );
        let (prepared, first_polls) = (Arc::clone(&self.prepared), Arc::clone(&self.first_polls));
        let gone = Gone(Arc::clone(&self.dropped));
        let body = serde_json::to_value(envelope.message()).unwrap();
        let footer = body["embeds"][0]["footer"]["text"]
            .as_str()
            .map(str::to_owned);
        async move {
            let _gone = gone;
            let seen = prepared.lock().unwrap().clone();
            first_polls.lock().unwrap().push(seen);
            let mut throttled = false;
            loop {
                if let Err(reason) = guard.begin() {
                    return WireOutcome::Unsent(reason);
                }
                posts.fetch_add(1, Ordering::SeqCst);
                match answer {
                    Answer::ThrottledThenWait if !throttled => {
                        throttled = true;
                        guard.throttled();
                        release.notified().await;
                        continue;
                    }
                    Answer::Hang => release.notified().await,
                    Answer::Uncertain => return WireOutcome::Uncertain("reset".into()),
                    _ => {}
                }
                return WireOutcome::Created(CreatedMessage {
                    id: 7_000 + posts.load(Ordering::SeqCst) as u64,
                    author_id: BOT,
                    content: String::new(),
                    footers: footer.clone().into_iter().collect(),
                });
            }
        }
    }
}

fn message(id: u64, author: u64, content: &str) -> ObservedMessage {
    ObservedMessage {
        channel_id: CHANNEL,
        ..super::repost_probe::message(id, author, content)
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

/// Waits until `count` sessions of this database block on a lock.
async fn lock_waiters(pool: &PgPool, count: i64) {
    let started = std::time::Instant::now();
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_stat_activity
              WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting == count {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{waiting} waiters"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn block_grants(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut blocker = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE o_piece_attempts IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    blocker
}

struct Approves(bool);

impl ApprovalCheck for Approves {
    fn current(&self, _approval_id: &str, _approved: &ApprovedRejected) -> Result<(), String> {
        if self.0 {
            Ok(())
        } else {
            Err("a later disposition".into())
        }
    }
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

fn live() -> Arc<dyn Fn() -> bool + Send + Sync> {
    Arc::new(|| true)
}

fn envelope() -> RepostEnvelope {
    let key = super::repost_probe::key("handed");
    RepostEnvelope::additional_for_test(
        CHANNEL,
        "p".into(),
        RepostIds::for_piece(&marker(&key)).unwrap(),
    )
}

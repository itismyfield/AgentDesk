//! The re-post turn sends through the channel writer's lease, gate and ledger, never beside
//! another post of the channel.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::PgPool;
use tokio::sync::{Notify, watch};

use super::repost_probe::absent_evidence;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::repost::admission::{Admitter, OriginalAttempt, OriginalGate};
use crate::services::tui_o::repost::dispatch::{self, Admission, RepostWriter};
use crate::services::tui_o::repost::identity::PieceKey;
use crate::services::tui_o::repost::io::probe::ProbeRead;
use crate::services::tui_o::repost::io::probe::evidence::{EvidenceScope, RunScope};
use crate::services::tui_o::repost::io::probe::matcher::ObservedMessage;
use crate::services::tui_o::repost::o_piece_attempts::{AttemptResult, attempts};
use crate::services::tui_o::repost::o_piece_delivery::{
    Receipt, ReceiptMethod, ReceiptOutcome, load, record_receipt,
};
use crate::services::tui_o::repost::provenance::ProvenanceLog;
use crate::services::tui_o::repost::runner::{
    ChannelTurn, DispatchIntent, RepostHook, Runner, TurnWriter, Turned,
};
use crate::services::tui_o::repost::send::{
    AttemptGuard, BoundedTransport, CreatedMessage, RepostEnvelope, WireOutcome,
};
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::shadow::{UnitKey, UnitKind};
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::store::ledger::PieceRecord;
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome};
use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
use crate::services::tui_o::writer::test_support::{
    BOT, CHANNEL, FakePort, Harness, Reply, Writer, append, halt, ledger_path, outcome, piece, row,
    spawn, switched_over, unit,
};
use crate::services::tui_o::writer::{
    DiscordPort, PostOutcome, SeenMessage, WriterAlarm, deliver, pieces,
};
use chrono::Utc;
use sha2::{Digest, Sha256};

#[path = "bo_post_tests.rs"]
mod bo_post;
#[path = "local_retry_repost_tests.rs"]
mod local_retry;
#[path = "reply_repost_tests.rs"]
mod reply_repost;
#[path = "scoped_repost_tests.rs"]
mod scoped;
#[path = "tool_result_repost_tests.rs"]
mod tool_result;

fn key(native_key: &str) -> PieceKey {
    PieceKey::new(unit(native_key), 0).unwrap()
}

/// Admits `native_key` as an uncertain on original of `payload`, slot 0 spent.
async fn admitted(pool: &PgPool, native_key: &str, payload: &str) -> PieceKey {
    let dir = tempfile::tempdir().unwrap();
    let mut log = ProvenanceLog::open(&dir.path().join("s.jsonl")).unwrap();
    let admitter = Admitter::new(pool, "node-a", BOT);
    let original = OriginalAttempt {
        serial: 3,
        key: key(native_key),
        payload: payload.into(),
        anchor: 40,
    };
    admitter.adopt_uncertain(&mut log, &original).await.unwrap();
    original.key
}

fn run_scope() -> RunScope {
    RunScope {
        holder: "node-a".into(),
        run: "run-f6".into(),
        credentials: "creds".into(),
        evidence_generation: 1,
    }
}

/// Re-post reads answer from the writer port's history. A send counts each request that leaves;
/// it may draw one 429 first, and it may stay in flight until `release`.
#[derive(Default)]
struct Io {
    port: Option<Arc<FakePort>>,
    reads: AtomicUsize,
    wire: Arc<AtomicUsize>,
    /// Requests in flight now.
    active: Arc<AtomicUsize>,
    throttle_first: AtomicBool,
    hold: AtomicBool,
    /// Notified once a request waits, after its 429 or while held.
    waiting: Arc<Notify>,
    release: Arc<Notify>,
    outcome: Mutex<Option<WireOutcome>>,
    drop_count: Mutex<Option<Arc<AtomicUsize>>>,
    dropped_count: Arc<Mutex<Vec<usize>>>,
    /// Every request body as it would leave.
    bodies: Mutex<Vec<serde_json::Value>>,
}

struct ObserveRequestDrop(Option<Arc<AtomicUsize>>, Arc<Mutex<Vec<usize>>>);

impl Drop for ObserveRequestDrop {
    fn drop(&mut self) {
        if let Some(count) = &self.0 {
            self.1.lock().unwrap().push(count.load(Ordering::SeqCst));
        }
    }
}

impl Io {
    fn over(port: &Arc<FakePort>) -> Arc<Self> {
        Arc::new(Self {
            port: Some(Arc::clone(port)),
            ..Self::default()
        })
    }

    fn wire(&self) -> usize {
        self.wire.load(Ordering::SeqCst)
    }

    fn seen(&self, channel: u64) -> Vec<ObservedMessage> {
        let Some(port) = &self.port else {
            return Vec::new();
        };
        let history = port.history.lock().unwrap();
        let observed = history.iter().map(|message| ObservedMessage {
            id: message.id,
            channel_id: channel,
            author_id: message.author_id,
            content: message.content.clone(),
            rich_embeds: 0,
            footers: Vec::new(),
            nonce: None,
        });
        observed.collect()
    }
}

impl ProbeRead for Io {
    fn credentials(&self) -> String {
        "creds".into()
    }

    fn message(
        &self,
        channel: u64,
        id: u64,
    ) -> impl Future<Output = Result<Option<ObservedMessage>, String>> + Send {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let found = self.seen(channel).into_iter().find(|seen| seen.id == id);
        async move { Ok(found) }
    }

    fn history(
        &self,
        channel: u64,
        before: Option<u64>,
        limit: u8,
    ) -> impl Future<Output = Result<Vec<ObservedMessage>, String>> + Send {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let mut page: Vec<_> = (self.seen(channel).into_iter())
            .filter(|seen| before.is_none_or(|before| seen.id < before))
            .collect();
        page.sort_by_key(|seen| std::cmp::Reverse(seen.id));
        page.truncate(limit.into());
        async move { Ok(page) }
    }
}

impl BoundedTransport for Io {
    fn create(
        &self,
        envelope: &RepostEnvelope,
        guard: AttemptGuard,
    ) -> impl Future<Output = WireOutcome> + Send + 'static {
        let body = serde_json::to_value(envelope.message()).unwrap();
        self.bodies.lock().unwrap().push(body.clone());
        let footer = body["embeds"][0]["footer"]["text"]
            .as_str()
            .map(str::to_owned);
        let content = body["content"].as_str().unwrap_or_default().to_owned();
        let (wire, active) = (Arc::clone(&self.wire), Arc::clone(&self.active));
        let (waiting, release) = (Arc::clone(&self.waiting), Arc::clone(&self.release));
        let throttle = self.throttle_first.load(Ordering::SeqCst);
        let hold = self.hold.load(Ordering::SeqCst);
        let port = self.port.clone();
        let outcome = self.outcome.lock().unwrap().clone();
        let drop_count = self.drop_count.lock().unwrap().clone();
        let dropped_count = Arc::clone(&self.dropped_count);
        async move {
            let _drop = ObserveRequestDrop(drop_count, dropped_count);
            if let Some(outcome @ WireOutcome::Unsent(_)) = outcome.clone() {
                return outcome;
            }
            let leave = || guard.begin().map(|()| wire.fetch_add(1, Ordering::SeqCst));
            if let Err(reason) = leave() {
                return WireOutcome::Unsent(reason);
            }
            if throttle {
                guard.throttled();
                if outcome == Some(WireOutcome::Throttled) {
                    return WireOutcome::Throttled;
                }
                waiting.notify_one();
                release.notified().await;
                if let Err(reason) = leave() {
                    return WireOutcome::Unsent(reason);
                }
            }
            active.fetch_add(1, Ordering::SeqCst);
            if hold {
                waiting.notify_one();
                release.notified().await;
            }
            active.fetch_sub(1, Ordering::SeqCst);
            if let Some(outcome) = outcome {
                return outcome;
            }
            // Discord ids grow, so the re-post lands after everything the channel already holds.
            let id = port.map_or(9_000, |port| port.say(BOT, &content).id);
            WireOutcome::Created(CreatedMessage {
                id,
                author_id: BOT,
                content,
                footers: footer.into_iter().collect(),
            })
        }
    }
}

fn sidecar(harness: &Harness) -> std::path::PathBuf {
    harness._runtime.path().join("repost").join("7.jsonl")
}

fn turn(harness: &Harness, pool: PgPool, io: &Arc<Io>) -> ChannelTurn<Io> {
    let runner = Runner::new(pool, BOT, run_scope());
    let io = Arc::clone(io);
    ChannelTurn::new(
        runner,
        Box::new(move || Some(Arc::clone(&io))),
        CHANNEL,
        sidecar(harness),
    )
}

fn unreachable() -> PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(200))
        .connect_lazy("postgres://agentdesk@127.0.0.1:1/none")
        .unwrap()
}

/// Counts the turns the actor asks of `inner`.
struct Counted<H> {
    inner: H,
    turns: Arc<AtomicUsize>,
}

impl<W, H: RepostHook<W>> RepostHook<W> for Counted<H> {
    fn turn<'a>(&'a mut self, writer: &'a mut W) -> Turned<'a, ()> {
        self.turns.fetch_add(1, Ordering::SeqCst);
        self.inner.turn(writer)
    }

    fn original(&mut self, serial: u64, record: PieceRecord) -> Turned<'_, OriginalGate> {
        self.inner.original(serial, record)
    }

    fn receipts(
        &mut self,
    ) -> Turned<'_, crate::services::tui_o::repost::projection::ReceiptOverlay> {
        self.inner.receipts()
    }
}

/// Evidence for `key` as this run would gather it now.
async fn evidence(pool: &PgPool, key: &PieceKey) -> DispatchIntent<'static> {
    let row = load(pool, key).await.unwrap().unwrap();
    let spent = attempts(pool, key).await.unwrap();
    let scope = EvidenceScope::of(&row, &spent, &run_scope()).unwrap();
    DispatchIntent::Auto(Box::new(absent_evidence(scope, run_scope())))
}

async fn results(pool: &PgPool, key: &PieceKey) -> Vec<Option<AttemptResult>> {
    let spent = attempts(pool, key).await.unwrap();
    spent.into_iter().map(|attempt| attempt.result).collect()
}

/// Whether message `id` already is `key`'s receipt, read back by recording it once more.
async fn is_receipt(pool: &PgPool, key: &PieceKey, id: u64) -> bool {
    let receipt = Receipt::for_test(key.clone(), id, BOT, None, ReceiptMethod::PostResponse);
    let outcome = record_receipt(pool, &receipt).await.unwrap();
    outcome == ReceiptOutcome::Known
}

async fn grant(runner: &mut Runner, writer: &mut Writer, pool: &PgPool, key: &PieceKey) -> bool {
    let intent = evidence(pool, key).await;
    let admitted = runner.try_next_dispatch(writer, intent);
    matches!(admitted.await.unwrap(), Admission::Granted { .. })
}

/// After a restart an admitted piece never posts as a fresh original; an unreadable admission
/// holds it until PostgreSQL can confirm its ownership.
#[tokio::test]
async fn f6_t10_recovered_admitted_piece_never_becomes_new_original_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let key = admitted(&pool, "f6-t10", "piece").await;
    let harness = Harness::new();
    harness.gate.acquired();
    let io = Io::over(&harness.port);
    let work = piece("f6-t10", "piece");
    let cases = [(pool.clone(), Step::Done), (unreachable(), Step::LeaseBusy)];
    for (pool, step) in cases {
        let hook = turn(&harness, pool, &io);
        let mut writer = harness.writer().with_repost(Some(Box::new(hook)));
        assert_eq!(writer.deliver(&work).await, step);
    }
    assert!(
        harness.port.posts().is_empty(),
        "recovery invents no original"
    );
    assert!(
        harness
            .channel()
            .ledger()
            .latest_piece(key.unit_for_test(), 0)
            .is_none()
    );
    pool.close().await;
    db.drop().await;
}

#[path = "../repost/writer_activation_tests.rs"]
mod activation;

#[path = "always_on_repost_tests.rs"]
mod always_on;

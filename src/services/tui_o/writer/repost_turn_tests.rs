//! The re-post turn sends through the channel writer's lease, gate and ledger, never beside
//! another post of the channel.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::PgPool;
use tokio::sync::{Notify, watch};

use crate::services::tui_o::repost::dispatch::RepostWriter;
use crate::services::tui_o::shadow::binding_reader::source_id_for;
use crate::services::tui_o::store::InitSource;
use crate::services::tui_o::store::ledger::{LedgerEntry, PieceOutcome, PieceRecord};
use crate::services::tui_o::writer::deliver::{ChannelWriter, Step};
use crate::services::tui_o::writer::test_support::{
    BOT, CHANNEL, FakePort, Harness, Writer, append, halt, ledger_path, outcome, piece, row, spawn,
    switched_over, unit,
};
use crate::services::tui_o::writer::{DiscordPort, PostOutcome, SeenMessage, WriterAlarm, deliver};
use chrono::Utc;

use super::repost_probe::absent_evidence;
use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::repost::admission::{Admitter, OriginalAttempt, OriginalGate};
use crate::services::tui_o::repost::dispatch::{self, Admission};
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

#[path = "../repost/writer_activation_tests.rs"]
mod activation;

#[path = "reply_repost_tests.rs"]
mod reply_repost;

#[path = "tool_result_repost_tests.rs"]
mod tool_result;

/// Whether message `id` already is `key`'s receipt, read back by recording it once more.
async fn is_receipt(pool: &PgPool, key: &PieceKey, id: u64) -> bool {
    let receipt = Receipt::for_test(key.clone(), id, BOT, None, ReceiptMethod::PostResponse);
    let outcome = record_receipt(pool, &receipt).await.unwrap();
    outcome == ReceiptOutcome::Known
}

/// An operator resume, an ordinary piece and an Auto re-post of one channel never overlap their
/// POSTs; the re-post goes once at the gate's epoch, and an excluded unit gets no slot.
#[tokio::test]
async fn f6_general_auto_and_resume_never_overlap_posts_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let excluded = admitted(&pool, "f6-excluded", "excluded piece").await;
    let (harness, path, _) = switched_over(b"");
    let epoch = harness.gate.acquired();
    let mut channel = harness.channel();
    let resumed = LedgerEntry::Prepared {
        reply_to: None,
        notice_origin: None,
        local_retry: None,
        serial: 0,
        unit_key: unit("resumed"),
        piece_index: 0,
        payload: "resumed payload".into(),
        anchor_id: 100,
        epoch,
    };
    channel.append_ledger(resumed).unwrap();
    let refused = LedgerEntry::Rejected {
        serial: 0,
        status: 403,
    };
    channel.append_ledger(refused).unwrap();
    let excluding = LedgerEntry::Excluded {
        unit_key: excluded.unit_for_test().clone(),
        reason: "operator".into(),
    };
    channel.append_ledger(excluding).unwrap();
    drop(channel);
    let resume = harness
        .store
        .record_operator_resume(CHANNEL, 0, "operator", "restored");
    resume.unwrap();
    let io = Io::over(&harness.port);
    io.hold.store(true, Ordering::SeqCst);
    let overlaps = Arc::new(AtomicUsize::new(0));
    let (active, seen) = (Arc::clone(&io.active), Arc::clone(&overlaps));
    let on_post = move || {
        if active.load(Ordering::SeqCst) > 0 {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    };
    *harness.port.on_post.lock().unwrap() = Some(Box::new(on_post));
    let hook = turn(&harness, pool.clone(), &io);
    let (stop, task) = spawn(harness.writer().with_repost(Some(Box::new(hook))));
    // Admitted later, so the excluded piece's evidence comes first, alone.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let auto = admitted(&pool, "f6-auto", "auto piece").await;
    // Two probe passes, 10 s and then 20 s apart, come before any re-post.
    let waiting = tokio::time::timeout(Duration::from_secs(60), io.waiting.notified());
    waiting.await.expect("the re-post leaves");
    assert_eq!(harness.port.posts(), ["resumed payload"]);
    append(&path, &row("m1", "ordinary"));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(harness.port.posts(), ["resumed payload"], "it waits");
    io.release.notify_one();
    for _ in 0..50 {
        if harness.port.posts().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    halt(stop, task).await;
    assert_eq!(harness.port.posts(), ["resumed payload", "ordinary"]);
    assert_eq!((overlaps.load(Ordering::SeqCst), io.wire()), (0, 1));
    let channel = harness.channel();
    let ledger = channel.ledger();
    assert!(ledger.violation().is_none());
    let (_, latest) = ledger.latest_piece(auto.unit_for_test(), 0).unwrap();
    let history = harness.port.history.lock().unwrap().clone();
    let reposted = history.iter().find(|seen| seen.content == "auto piece");
    let reposted = reposted.unwrap().id;
    let posted = Some(PieceOutcome::Posted(reposted));
    assert_eq!((latest.epoch, &latest.outcome), (epoch, &posted));
    let created = [Some(AttemptResult::Uncertain), Some(AttemptResult::Created)];
    assert_eq!(results(&pool, &auto).await, created);
    assert!(is_receipt(&pool, &auto, reposted).await);
    assert_eq!(results(&pool, &excluded).await.len(), 1);
    pool.close().await;
    db.drop().await;
}

/// A Prepared the channel left open is settled from history before Auto takes a slot, so the
/// re-post's Prepared is never a second open one.
#[tokio::test]
async fn f6_t09_open_prepared_blocks_every_sender_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let key = admitted(&pool, "f6-t09", "piece").await;
    let harness = Harness::new();
    let epoch = harness.gate.acquired();
    let open = LedgerEntry::Prepared {
        reply_to: None,
        notice_origin: None,
        local_retry: None,
        serial: 0,
        unit_key: unit("left-open"),
        piece_index: 0,
        payload: "left open".into(),
        anchor_id: 100,
        epoch,
    };
    harness.channel().append_ledger(open).unwrap();
    let landed = harness.port.say(BOT, "left open").id;
    let mut writer = harness.writer();
    writer.set_live(true);
    let io = Io::over(&harness.port);
    let mut runner = Runner::new(pool.clone(), BOT, run_scope());
    let intent = evidence(&pool, &key).await;
    let admitted = runner.try_next_dispatch(&mut writer, intent);
    let Admission::Granted { permit, lease } = admitted.await.unwrap() else {
        panic!("granted once the open one is settled");
    };
    let ledger = TurnWriter::ledger(&mut writer);
    assert_eq!(
        ledger.piece(0).unwrap().outcome,
        Some(PieceOutcome::Posted(landed)),
        "Auto must settle the existing Prepared from history before granting"
    );
    assert_eq!(ledger.next_serial(), 1);
    assert_eq!(io.wire(), 0);
    let started = dispatch::start(&mut writer, permit, lease, &*io).await;
    started.finish(&mut writer, &pool).await.unwrap();
    assert!(!writer.is_stopped());
    let ledger = TurnWriter::ledger(&mut writer);
    let (serial, latest) = ledger.latest_piece(key.unit_for_test(), 0).unwrap();
    assert_eq!(
        (serial, &latest.outcome),
        (1, &Some(PieceOutcome::Posted(landed + 1)))
    );
    assert_eq!(io.wire(), 1);
    pool.close().await;
    db.drop().await;
}

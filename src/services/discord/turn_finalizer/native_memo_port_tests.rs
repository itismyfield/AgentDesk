//! A kept port is still driven on the polls whose observation the memo answers.
use super::*;
use crate::services::tui_o::writer::actor::native_input::{
    EvidencePort, NativePort, Snapshot, Terminal,
};
use crate::services::tui_o::writer::input_facts::native::{Barrier, Registration, terminal::Tail};
use crate::services::tui_o::writer::input_notices::NoticeOrigin;
use std::sync::atomic::{AtomicUsize, Ordering};

type Held<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// The real port, counting its retry, snapshot and Idle abstain calls and what it is handed.
/// A set `stamp` replaces the registrations fingerprint of each offered observation.
struct Counted {
    inner: Arc<dyn EvidencePort>,
    calls: [AtomicUsize; 4],
    rejected_offers: AtomicUsize,
    stamp: std::sync::Mutex<Option<String>>,
}
impl EvidencePort for Counted {
    fn snapshot(&self, origin: NoticeOrigin) -> Held<'_, Result<Snapshot, String>> {
        self.calls[1].fetch_add(1, Ordering::SeqCst);
        self.inner.snapshot(origin)
    }
    fn snapshot_since<'a>(
        &'a self,
        origin: NoticeOrigin,
        known: Option<&'a [u64]>,
    ) -> Held<'a, Result<Option<Snapshot>, String>> {
        Box::pin(async move {
            let snapshot = self.inner.snapshot_since(origin, known).await;
            if matches!(snapshot, Ok(Some(_))) {
                self.calls[1].fetch_add(1, Ordering::SeqCst);
            }
            snapshot
        })
    }
    fn offer(
        &self,
        mut observed: Observation,
        mut current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> Held<'_, Result<bool, String>> {
        self.calls[3].fetch_add(1, Ordering::SeqCst);
        if let Some(stamp) = self.stamp.lock().unwrap().clone() {
            observed.registrations_fingerprint = stamp.clone();
            current.registrations_fingerprint = stamp;
        }
        Box::pin(async move {
            let result = self.inner.offer(observed, current, index, origin).await;
            if result.is_err() {
                self.rejected_offers.fetch_add(1, Ordering::SeqCst);
            }
            result
        })
    }
    fn abstain(
        &self,
        observed: Observation,
        current: Observation,
        proofs: (Vec<Barrier>, Vec<Barrier>),
        idle: bool,
        origin: NoticeOrigin,
    ) -> Held<'_, Result<(), String>> {
        self.calls[2].fetch_add(usize::from(idle), Ordering::SeqCst);
        self.calls[3].fetch_add(1, Ordering::SeqCst);
        self.inner.abstain(observed, current, proofs, idle, origin)
    }
    fn receipt(
        &self,
        observed: Observation,
        current: Observation,
        index: usize,
        origin: NoticeOrigin,
    ) -> Held<'_, Result<(), String>> {
        self.calls[3].fetch_add(1, Ordering::SeqCst);
        self.inner.receipt(observed, current, index, origin)
    }
    fn terminal(
        &self,
        observed: Observation,
        ticket: Registration,
        tail: Tail,
        origin: NoticeOrigin,
    ) -> Held<'_, Terminal> {
        self.calls[3].fetch_add(1, Ordering::SeqCst);
        self.inner.terminal(observed, ticket, tail, origin)
    }
    fn retry(&self) -> Held<'_, ()> {
        self.calls[0].fetch_add(1, Ordering::SeqCst);
        self.inner.retry()
    }
}

async fn poll(capture: &mut SupplyCapture, port: &NativePort) {
    capture.sources.follow(&mut capture.writer).unwrap();
    capture
        .sources
        .capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed)
        .unwrap();
    capture.sources.tend(&mut capture.writer).unwrap();
    capture.sources.offer_native(port).await;
}

/// A registered native turn without custody yet, its capture and the counted real port.
struct Rig {
    runtime: crate::config::TestRuntimeRootGuard,
    db: crate::db::auto_queue::test_support::TestPostgresDb,
    pool: sqlx::PgPool,
    f: Fixture,
    shared: Arc<SharedData>,
    turn: (TurnKey, Arc<CancelToken>),
    capture: SupplyCapture,
    counted: Arc<Counted>,
    port: NativePort,
}
impl Rig {
    /// A withdrawn input's notice needs the pool, so its one connection lets a test starve it.
    async fn new(channel: u64, withdraw: bool) -> Self {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = match withdraw {
            true => db.connect_and_migrate_with_max_connections(1).await,
            false => db.connect_and_migrate().await,
        };
        let f = Fixture::at(runtime.path().join("runtime/kept-port.json"), channel, true);
        supply_rows(&f, withdraw, true);
        let shared = b2b_shared(Some(pool.clone()));
        let turn = b2b_active(&f, &shared).await;
        b2b_row(&f);
        let capture = SupplyCapture::new(&f, &runtime.path().join("kept-port-store"), true);
        let real = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
            f.ticket.channel_id,
            shared.clone(),
            capture.bindings.clone(),
        );
        let counted = Arc::new(Counted {
            inner: real.inner,
            calls: Default::default(),
            rejected_offers: Default::default(),
            stamp: Default::default(),
        });
        let port = NativePort {
            inner: counted.clone(),
        };
        Self {
            runtime,
            db,
            pool,
            f,
            shared,
            turn,
            capture,
            counted,
            port,
        }
    }
    fn calls(&self) -> [usize; 4] {
        self.counted
            .calls
            .each_ref()
            .map(|c| c.load(Ordering::SeqCst))
    }
    fn saved(&self) -> crate::services::tui_input::human_frame::history::v2::native::Settlement {
        let (history, ticket) = (&self.f.history, &self.f.ticket);
        history.native_settlement("native-fixture", ticket).unwrap()
    }
    fn receipts(&self) -> Vec<String> {
        let mut seen = (self.f.history.native_classification_registrations()).unwrap();
        seen.remove(0).receipts
    }
    async fn custody(&self) {
        let (key, actor) = self.turn.clone();
        supply_register(&self.f, &self.shared, key, Some(actor)).await;
    }
    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

use crate::services::discord::turn_completion_events::subscribe_turn_completion_events as completions;

#[tokio::test]
async fn a_cleanup_left_by_a_failed_submit_is_finished_by_the_kept_ports_retry_pg() {
    let mut rig = Rig::new(83850022, true).await;
    rig.custody().await;
    let mut events = completions(&rig.shared);
    // The only connection is busy, so the notice cannot be queued: the result is saved and its
    // cleanup stays owed.
    let held = rig.pool.acquire().await.unwrap();
    poll(&mut rig.capture, &rig.port).await;
    let owed = rig.saved();
    assert!(owed.outcome.is_some() && !owed.cleanup_complete && events.try_recv().is_err());
    drop(held);
    let retried = rig.calls()[0];
    poll(&mut rig.capture, &rig.port).await;
    let done = rig.saved();
    assert_eq!(
        (rig.calls()[0], &done.outcome),
        (retried + 1, &owed.outcome)
    );
    assert!(done.cleanup_complete && events.try_recv().unwrap().queue_is_eligible());
    rig.close().await;
}

#[tokio::test]
async fn a_held_native_offer_resumes_after_turn_owner_returns_pg() {
    use serenity::model::id::{MessageId, UserId};

    let mut rig = Rig::new(83850025, false).await;
    rig.custody().await;
    let (key, actor) = &rig.turn;
    let mailbox = rig.shared.mailbox(key.channel_id);
    let user = UserId::new(7);
    let message = MessageId::new(key.user_msg_id);
    let successor = CancelToken::from_persisted_turn_nonce(actor.turn_nonce().map(str::to_owned));
    mailbox
        .restore_active_turn(Arc::new(successor), user, message)
        .await;
    let mut events = completions(&rig.shared);

    for _ in 0..3 {
        poll(&mut rig.capture, &rig.port).await;
    }
    assert_eq!(rig.counted.rejected_offers.load(Ordering::SeqCst), 1);
    assert!(rig.saved().outcome.is_none() && events.try_recv().is_err());

    mailbox
        .restore_active_turn(actor.clone(), user, message)
        .await;
    poll(&mut rig.capture, &rig.port).await;
    let saved = rig.saved();
    assert_eq!(saved.outcome.unwrap().disposition, Disposition::Executed);
    assert!(saved.cleanup_complete && events.try_recv().unwrap().queue_is_eligible());
    poll(&mut rig.capture, &rig.port).await;
    assert!(events.try_recv().is_err());
    rig.close().await;
}

#[tokio::test]
async fn a_cut_source_submits_nothing_until_a_reopened_seed_reads_new_rows_pg() {
    use sha2::Digest;
    let mut rig = Rig::new(83850021, false).await;
    // Populate the seed before custody arrives. An empty view can skip the Idle handoff.
    poll(&mut rig.capture, &rig.port).await;
    assert!(rig.capture.sources.native_reductions() > 0 && rig.receipts().is_empty());
    rig.custody().await;
    // Cut the same inode inside the row the receipt names; the registration offset is 0.
    let path = rig.f.ticket.source.as_ref().unwrap().transcript.clone();
    let bytes = std::fs::read(&path).unwrap();
    let ends = bytes.iter().enumerate().filter(|(_, b)| **b == b'\n');
    let kept = ends.map(|(at, _)| at + 1).nth(1).unwrap();
    let file = std::fs::File::options().append(true).open(&path).unwrap();
    file.set_len(kept as u64).unwrap();
    let (before, capture) = (rig.calls(), &mut rig.capture);
    capture.sources.follow(&mut capture.writer).unwrap();
    let read =
        (capture.sources).capture(&mut capture.writer, &mut capture.deriver, &mut capture.owed);
    assert!(read.is_err(), "the cut halts the channel");
    capture.sources.offer_native(&rig.port).await;
    assert_eq!(
        rig.calls()[3],
        before[3],
        "nothing of the cut prefix is offered"
    );
    assert!(rig.receipts().is_empty() && rig.saved().outcome.is_none());
    // Opened again at the surviving prefix, the source is a new seed and receipts its new row.
    let user = serde_json::json!({"type":"user","uuid":"again","sessionId":"native","message":{"content":"한국어 원본 입력"}});
    let end = serde_json::json!({"type":"system","subtype":"turn_duration"});
    std::io::Write::write_all(&mut &file, format!("{user}\n{end}\n").as_bytes()).unwrap();
    let prefix = hex::encode(sha2::Sha256::digest(&bytes[..kept]));
    let store = rig.runtime.path().join("reopened-store");
    let mut reopened = SupplyCapture::resume_at(&rig.f, &store, true, kept as u64, prefix);
    reopened.poll(&rig.shared).await;
    assert_eq!(rig.receipts(), ["again"]);
    assert_eq!(
        rig.saved().outcome.unwrap().disposition,
        Disposition::Executed
    );
    rig.close().await;
}

/// A restored input's record refused at an unchanged history is not tried again on every
/// publishing cycle; a new stamp is recorded at once.
#[tokio::test]
async fn a_refused_boot_record_is_tried_once_until_its_input_changes_pg() {
    use crate::services::discord::turn_finalizer::terminal_handler::native_supply::BOOT_RECORDS;
    let runtime = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = runtime.path().join("runtime");
    let f = Fixture::at(root.join("injected_frames.json"), 83850031, true);
    supply_rows(&f, false, true);
    f.history
        .note_native_any_key("native-fixture", &f.ticket)
        .unwrap();
    let source = f.ticket.source.as_ref().unwrap();
    let own = (
        source.transcript.as_path(),
        0,
        "user",
        Some("own"),
        "한국어 원본 입력",
    );
    assert_eq!(
        f.history.receipt("native-fixture", &f.ticket.key, own),
        Some(true)
    );
    b2b_row(&f);
    let mut shared = b2b_shared(Some(pool.clone()));
    Arc::get_mut(&mut shared)
        .unwrap()
        .restart
        .current_generation = 2;
    crate::services::discord::turn_finalizer::native_prepare::BootInputs::prepare(&root, 2)
        .unwrap()
        .restore(&shared)
        .await
        .unwrap();
    let mut capture = SupplyCapture::new(&f, &runtime.path().join("refused-boot-store"), true);
    let real = crate::services::discord::turn_finalizer::terminal_handler::native_supply::port(
        f.ticket.channel_id,
        shared.clone(),
        capture.bindings.clone(),
    );
    let counted = Arc::new(Counted {
        inner: real.inner,
        calls: Default::default(),
        rejected_offers: Default::default(),
        stamp: std::sync::Mutex::new(Some("stale".into())),
    });
    let port = NativePort {
        inner: counted.clone(),
    };
    let saved = || {
        let saved = f.history.native_settlement("native-fixture", &f.ticket);
        saved.unwrap().outcome
    };
    let records = || BOOT_RECORDS.with(std::cell::Cell::get);
    for _ in 0..3 {
        poll(&mut capture, &port).await;
    }
    assert_eq!((records(), saved()), (1, None));
    *counted.stamp.lock().unwrap() = None;
    poll(&mut capture, &port).await;
    assert_eq!(records(), 2);
    assert_eq!(saved().unwrap().disposition, Disposition::Executed);
    pool.close().await;
    db.drop().await;
}

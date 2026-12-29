use super::super::admission_tests::{admit_on, sidecar};
use super::*;
use crate::logging::pg_census::test_access as census;
use crate::services::tui_o::repost::identity::PieceKey;
use crate::services::tui_o::repost::{o_piece_attempts, o_piece_delivery};
use crate::services::tui_o::store::ledger::PIECE_READS;
use std::sync::Mutex;
use std::time::Duration;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::prelude::*;

#[derive(Clone, Default)]
struct Reports(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Reports {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields(BTreeMap<String, String>);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                self.0.insert(field.name().into(), format!("{value:?}"));
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields
            .0
            .get("message")
            .is_some_and(|s| s.contains("re-post backlog"))
        {
            self.0.lock().unwrap().push(fields.0);
        }
    }
}

fn turn_with(
    pool: PgPool,
    io: &Arc<Io>,
    path: &std::path::Path,
    opened: &Arc<AtomicUsize>,
) -> ChannelTurn<Io> {
    ChannelTurn::new(
        Runner::new(pool, BOT, run()),
        {
            let (io, opened) = (Arc::clone(io), Arc::clone(opened));
            Box::new(move || {
                opened.fetch_add(1, Ordering::SeqCst);
                Some(Arc::clone(&io))
            })
        },
        CHANNEL,
        path.to_owned(),
    )
}

fn old_backlog(writer: &mut Writer) {
    writer.settled(
        "old-not-found",
        "old payload",
        LedgerEntry::NotFound { serial: 0 },
    );
    writer.settled(
        "old-unresolved",
        "other old payload",
        LedgerEntry::Unresolved {
            serial: 1,
            reason: "old read failed".into(),
        },
    );
}

#[tokio::test]
async fn d4act3_channel_turn_reports_old_backlog_once_across_reopen_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(&dir);
    old_backlog(&mut writer);
    let ledger_path = dir
        .path()
        .join("o_store")
        .join(CHANNEL.to_string())
        .join("ledger.jsonl");
    let original_bytes = std::fs::read(&ledger_path).unwrap();
    let io = Arc::new(Io::new());
    let opened = Arc::new(AtomicUsize::new(0));
    let path = dir.path().join("backlog-provenance.jsonl");
    let reports = Reports::default();
    let subscriber = tracing::Dispatch::new(tracing_subscriber::registry().with(reports.clone()));
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    turn.turn(&mut writer)
        .with_subscriber(subscriber.clone())
        .await;
    let state = ProvenanceLog::open(&path).unwrap();
    assert!(
        state.state().reported_for_test(0) && state.state().reported_for_test(1),
        "actual turn durably reports both old pieces"
    );
    assert_eq!(state.state().pending().count(), 0);
    let events = reports.0.lock().unwrap().clone();
    assert_eq!(
        events.len(),
        1,
        "first turn produces one operational report"
    );
    assert_eq!(events[0]["count"], "2");
    assert_eq!(events[0]["channel"], CHANNEL.to_string());
    for name in ["old-not-found", "old-unresolved", "BeforeActivation"] {
        assert!(events[0]["pieces"].contains(name), "{events:?}");
    }
    assert!(
        !events[0]["pieces"].contains("old payload"),
        "report contains keys, not payloads"
    );
    turn.turn(&mut writer)
        .with_subscriber(subscriber.clone())
        .await;
    drop(turn);
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    turn.turn(&mut writer)
        .with_subscriber(subscriber.clone())
        .await;
    turn.turn(&mut writer).with_subscriber(subscriber).await;
    assert_eq!(
        reports.0.lock().unwrap().len(),
        1,
        "repeat/reopen never duplicate a report"
    );
    assert_eq!(io.posts.load(Ordering::SeqCst), 0);
    assert_eq!(writer.prepared, 0);
    assert_eq!(
        std::fs::read(&ledger_path).unwrap(),
        original_bytes,
        "original ledger is preserved"
    );
    for table in ["o_piece_delivery", "o_piece_attempts", "o_piece_receipts"] {
        let count: i64 =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "old backlog never enters {table}");
    }
    assert_eq!(
        std::fs::read_to_string(&path)
            .unwrap()
            .matches("backlog_reported")
            .count(),
        1
    );
    use crate::services::tui_o::repost::admission::OriginalGate;
    let serial = writer.ledger().next_serial();
    let prepared = LedgerEntry::Prepared {
        serial,
        unit_key: unit("uncertain"),
        piece_index: 0,
        payload: "pending reply".into(),
        anchor_id: writer.ledger().anchor(),
        epoch: 1,
        tool_card_members: vec![],
        nonce: None,
        local_retry: None,
        summary: None,
        notice_origin: None,
        reply_to: None,
    };
    writer.store.append_ledger(prepared).unwrap();
    let piece = writer.ledger().piece(serial).unwrap().clone();
    assert_eq!(
        RepostHook::<Writer>::original(&mut turn, serial, piece.clone()).await,
        OriginalGate::SendPgManaged
    );
    writer
        .store
        .append_ledger(LedgerEntry::Unresolved {
            serial,
            reason: "interrupted read".into(),
        })
        .unwrap();
    drop(turn);
    let mut reopened = turn_with(pool.clone(), &io, &path, &opened);
    reopened.turn(&mut writer).await;
    assert_eq!(
        RepostHook::<Writer>::original(&mut reopened, serial, piece).await,
        OriginalGate::Admitted
    );
    pool.close().await;
    db.drop().await;
}

async fn receipt(pool: &PgPool, key: &PieceKey, message_id: u64) {
    use o_piece_delivery::{Receipt, ReceiptMethod, ReceiptOutcome};
    let receipt = Receipt::for_test(key.clone(), message_id, BOT, None, ReceiptMethod::Marker);
    let outcome = o_piece_delivery::record_receipt(pool, &receipt)
        .await
        .unwrap();
    assert!(
        matches!(outcome, ReceiptOutcome::Recorded { .. }),
        "{outcome:?}"
    );
}

async fn borrowed(
    turn: &mut ChannelTurn<Io>,
    writer: &mut Writer,
    (census, acquires): &(tracing::Dispatch, impl Fn(&str) -> u64),
) -> u64 {
    let before = acquires("tui_o.repost");
    async { turn.turn(writer).await }
        .with_subscriber(census.clone())
        .await;
    acquires("tui_o.repost") - before
}

async fn advance(by: Duration) {
    tokio::time::pause();
    tokio::time::advance(by).await;
    tokio::time::resume();
}

#[tokio::test]
async fn i8468_quiet_repost_turn_borrows_no_pg_until_work_or_wake_pg() {
    let db = TestPostgresDb::create().await;
    let migrated = db.connect_and_migrate().await;
    let pool = census::census_pool(&db.database_url, 4).await;
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(&dir);
    let (io, opened) = (Arc::new(Io::new()), Arc::new(AtomicUsize::new(0)));
    let path = dir.path().join("quiet-provenance.jsonl");
    const HISTORY: u64 = 1_024;
    for serial in 0..HISTORY {
        writer.posted(
            &format!("historical-{serial}"),
            "already delivered",
            1_000 + serial,
        );
    }
    let done = admit_on(&pool, &mut sidecar(&dir), &[(3, "done")], "done payload").await;
    receipt(&pool, &done[0], 7_001).await;
    let census = census::acquire_census();
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    let piece_reads = || PIECE_READS.with(std::cell::Cell::get);
    PIECE_READS.with(|reads| reads.set(0));
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "boot reads PG"
    );
    assert_eq!(piece_reads(), HISTORY as usize);
    PIECE_READS.with(|reads| reads.set(0));
    writer.guards.store(0, Ordering::SeqCst);

    let (mut reading, mut total) = (Vec::new(), 0);
    for second in 0..59 {
        let acquires = borrowed(&mut turn, &mut writer, &census).await;
        total += acquires;
        if acquires > 0 {
            reading.push(second);
        }
        advance(Duration::from_secs(1)).await;
    }
    eprintln!(
        "i8468 idle minute: {} of 59 polls borrowed, {total} acquires",
        reading.len()
    );
    assert_eq!(
        reading,
        [30],
        "polls that borrowed in one idle minute ({total} acquires)"
    );

    assert_eq!(
        writer.guards.load(Ordering::SeqCst),
        1,
        "refresh alone checks the guard"
    );
    assert_eq!(
        piece_reads(),
        0,
        "the idle refresh never rereads posted history"
    );

    writer.posted("new-output", "new output", 3_000);
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "new output reads PG"
    );
    assert_eq!(
        piece_reads(),
        1,
        "new output reads only its serial, even after moving the anchor"
    );
    assert_eq!(borrowed(&mut turn, &mut writer, &census).await, 0);
    PIECE_READS.with(|reads| reads.set(0));
    RepostHook::<Writer>::wake(&mut turn);
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "a wake reads PG"
    );
    assert_eq!(piece_reads(), 0, "wake does not discard the scan");
    assert_eq!(borrowed(&mut turn, &mut writer, &census).await, 0);

    writer.source_allowed.store(false, Ordering::SeqCst);
    RepostHook::<Writer>::wake(&mut turn);
    assert_eq!(borrowed(&mut turn, &mut writer, &census).await, 0);
    assert!(!writer.live.load(Ordering::SeqCst));
    writer.source_allowed.store(true, Ordering::SeqCst);
    assert!(borrowed(&mut turn, &mut writer, &census).await > 0);
    drop(turn);
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "restart reads PG"
    );
    assert_eq!(borrowed(&mut turn, &mut writer, &census).await, 0);

    let other = tempfile::tempdir().unwrap();
    let open = admit_on(&pool, &mut sidecar(&other), &[(4, "open")], "open payload").await;
    let granted = super::super::admission_tests::next_grant(&pool, &open[0]).await;
    assert!(matches!(
        granted,
        o_piece_attempts::GrantOutcome::Granted(_)
    ));
    receipt(&pool, &open[0], 7_002).await;
    drop(turn);
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    for _ in 0..3 {
        assert!(
            borrowed(&mut turn, &mut writer, &census).await > 0,
            "an open slot behind a receipt keeps its expiry read"
        );
    }
    assert_eq!(io.posts.load(Ordering::SeqCst), 0);
    pool.close().await;
    migrated.close().await;
    db.drop().await;
}

#[tokio::test]
async fn waiting_probe_borrows_no_pg_until_its_pass_is_due_pg() {
    let db = TestPostgresDb::create().await;
    let migrated = db.connect_and_migrate().await;
    let pool = census::census_pool(&db.database_url, 4).await;
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(&dir);
    let (io, opened) = (Arc::new(Io::new()), Arc::new(AtomicUsize::new(0)));
    let path = dir.path().join("waiting-provenance.jsonl");
    let census = census::acquire_census();
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    for id in [898, 904, 902] {
        writer.posted(&format!("prior-proof-{id}"), "removed proof", id);
    }
    assert!(borrowed(&mut turn, &mut writer, &census).await > 0);
    writer.posted("reordered-proof", "permission proof", 900);
    assert_eq!(writer.store.ledger().anchor(), 904);
    let other = tempfile::tempdir().unwrap();
    admit_on(
        &pool,
        &mut sidecar(&other),
        &[(5, "waiting")],
        "waiting payload",
    )
    .await;
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "the first turn with an admission reads PG and schedules a pass"
    );
    let mut reading = Vec::new();
    for second in 1..=10 {
        advance(Duration::from_secs(1)).await;
        if borrowed(&mut turn, &mut writer, &census).await > 0 {
            reading.push(second);
        }
    }
    assert_eq!(
        reading,
        [10],
        "polls that borrowed before and at the first pass"
    );
    assert_eq!(
        io.reader.reads(),
        4,
        "the third proof is readable despite an unchanged anchor"
    );
    RepostHook::<Writer>::wake(&mut turn);
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "a wake reads PG"
    );
    assert_eq!(io.posts.load(Ordering::SeqCst), 0);
    pool.close().await;
    migrated.close().await;
    db.drop().await;
}

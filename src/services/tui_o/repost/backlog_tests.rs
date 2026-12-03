use super::*;
use std::sync::Mutex;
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
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn d4act3_backlog_append_failure_blocks_ready_repost_and_retries_after_reopen_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(&dir);
    old_backlog(&mut writer);
    writer.settled(
        "proof",
        "permission proof",
        LedgerEntry::Posted {
            serial: 2,
            msg_id: 900,
            confirmation: None,
        },
    );
    let ready =
        admit_on(&pool, &mut sidecar(&dir), &[(3, "ready")], "ready payload").await[0].clone();
    let io = Arc::new(Io::new());
    let opened = Arc::new(AtomicUsize::new(0));
    let path = dir.path().join("backlog-provenance.jsonl");
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    turn.runner_mut()
        .probes_mut()
        .insert(ready.clone(), ready_probe(&pool, &ready, &io).await);
    turn.fail_log_after(writer.store.ledger().next_serial(), Some(20));
    let reports = Reports::default();
    let subscriber = tracing::Dispatch::new(tracing_subscriber::registry().with(reports.clone()));
    turn.turn(&mut writer)
        .with_subscriber(subscriber.clone())
        .await;
    assert!(
        turn.log_slot().is_none(),
        "failed report append drops the poisoned sidecar"
    );
    assert!(!writer.live.load(Ordering::SeqCst));
    assert_eq!(
        opened.load(Ordering::SeqCst),
        0,
        "report failure prevents transport opening"
    );
    assert_eq!(io.posts.load(Ordering::SeqCst), 0);
    assert_eq!(
        o_piece_attempts::attempts(&pool, &ready)
            .await
            .unwrap()
            .len(),
        1
    );
    let events = reports.0.lock().unwrap().clone();
    assert_eq!(events.len(), 1);
    assert!(events[0]["message"].contains("failed"));
    assert!(events[0].contains_key("error"));
    assert!(
        !events[0].contains_key("count"),
        "failure is never a successful zero report"
    );
    let reopened = ProvenanceLog::open(&path).unwrap();
    assert!(!reopened.state().reported_for_test(0) && !reopened.state().reported_for_test(1));
    drop(reopened);
    turn.turn(&mut writer).with_subscriber(subscriber).await;
    assert_eq!(
        io.posts.load(Ordering::SeqCst),
        1,
        "reopened report succeeds before ready dispatch"
    );
    let reopened = ProvenanceLog::open(&path).unwrap();
    assert!(reopened.state().reported_for_test(0) && reopened.state().reported_for_test(1));
    assert_eq!(
        reports.0.lock().unwrap().len(),
        2,
        "one failure, then one nonzero report"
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

/// Pool acquires one actual turn makes under its own census path, `tui_o.repost`.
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

/// #8468 RED→GREEN: a channel with nothing to re-post borrowed PostgreSQL on every 1 s poll
/// (`tui_o.repost` 81.7/s). A quiet turn now borrows nothing until new output, a wake (clear,
/// cancel, rescope), a new runner (restart) or the refresh; an open slot behind a receipt keeps
/// every turn reading so its expiry is still settled.
#[tokio::test]
async fn i8468_quiet_repost_turn_borrows_no_pg_until_work_or_wake_pg() {
    let db = TestPostgresDb::create().await;
    let migrated = db.connect_and_migrate().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .acquire_time_level(log::LevelFilter::Debug)
        .connect(&db.database_url)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut writer = Writer::new(&dir);
    let (io, opened) = (Arc::new(Io::new()), Arc::new(AtomicUsize::new(0)));
    let path = dir.path().join("quiet-provenance.jsonl");
    let done = admit_on(&pool, &mut sidecar(&dir), &[(3, "done")], "done payload").await;
    receipt(&pool, &done[0], 7_001).await;
    let census = crate::logging::pg_census::tests::acquire_census();
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "boot reads PG"
    );

    // One minute of 1 s polls, as the idle-observation log counts them: only the refresh reads.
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

    let serial = writer.store.ledger().next_serial();
    let posted = LedgerEntry::Posted {
        serial,
        msg_id: 901,
        confirmation: None,
    };
    writer.settled("new-output", "new output", posted);
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "new output reads PG"
    );
    assert_eq!(borrowed(&mut turn, &mut writer, &census).await, 0);
    // Clear, cancel and rescope reach the hook as this one wake (`publishing.rs`).
    RepostHook::<Writer>::wake(&mut turn);
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "a wake reads PG"
    );
    assert_eq!(borrowed(&mut turn, &mut writer, &census).await, 0);
    drop(turn);
    let mut turn = turn_with(pool.clone(), &io, &path, &opened);
    assert!(
        borrowed(&mut turn, &mut writer, &census).await > 0,
        "restart reads PG"
    );
    assert_eq!(borrowed(&mut turn, &mut writer, &census).await, 0);

    // Grant, then a receipt, then a new runner's full turns: the open slot stays visible.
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

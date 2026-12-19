use super::*;
use crate::services::tui_o::repost::identity::piece_of;
use crate::services::tui_o::repost::io::probe::evidence::{FIRST_PASS_AFTER, SECOND_PASS_AFTER};
use crate::services::tui_o::repost::o_piece_attempts::AttemptResult;
use crate::services::tui_o::repost::o_piece_delivery::{
    Receipt, ReceiptMethod, ReceiptOutcome, record_receipt,
};
use crate::services::tui_o::repost::runner::ChannelTurn;
use crate::services::tui_o::store::delivery_evidence;
use crate::services::tui_o::writer::test_support::Reply;
use std::time::Duration;

fn sidecar(harness: &Harness) -> std::path::PathBuf {
    harness._runtime.path().join("repost").join("7.jsonl")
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

fn default_hook(harness: &Harness, pool: PgPool, io: &Arc<Io>) -> ChannelTurn<Io> {
    let runner = Runner::new(pool, BOT, run_scope());
    let io = Arc::clone(io);
    ChannelTurn::new(
        runner,
        Box::new(move || Some(Arc::clone(&io))),
        CHANNEL,
        sidecar(harness),
    )
}

async fn confirmation_case(found: bool, restart: bool) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let harness = Harness::new();
    harness.port.use_fast_settlement();
    harness.gate.acquired();
    let io = Io::over(&harness.port);
    let hook = default_hook(&harness, pool.clone(), &io);
    let mut writer = harness.writer().with_repost(Some(Box::new(hook)));
    let proof_body = "read permission\n\"확인\"";
    let proof = piece("proof", proof_body);
    assert_eq!(writer.deliver(&proof).await, Step::Done);
    let posted = writer.store().ledger().piece(0).unwrap();
    assert_eq!(posted.payload.capacity(), 0);
    assert_eq!(piece_of(posted), Some(key("proof")));
    harness.port.replies.lock().unwrap().push_back(if found {
        Reply::CreatedUnseen
    } else {
        Reply::Unsent
    });
    harness.port.unreadable.store(true, Ordering::SeqCst);
    assert_eq!(
        writer.deliver(&piece("answer", "one answer")).await,
        Step::Done
    );
    harness.port.unreadable.store(false, Ordering::SeqCst);

    tokio::time::pause();
    // Keep PG I/O from advancing the paused clock to its connection timeout.
    let clock = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    writer.repost_turn_for_test().await;
    let answer = key("answer");
    assert!(
        load(&pool, &answer).await.unwrap().is_some(),
        "default path admits the uncertain original"
    );
    assert_eq!(
        results(&pool, &answer).await,
        [Some(AttemptResult::Uncertain)]
    );
    assert_eq!(io.wire(), 0);
    let reads = io.reads.load(Ordering::SeqCst);
    tokio::time::advance(FIRST_PASS_AFTER - Duration::from_nanos(1)).await;
    writer.repost_turn_for_test().await;
    assert_eq!(
        io.reads.load(Ordering::SeqCst),
        reads,
        "first confirmation cannot start early"
    );
    tokio::time::advance(Duration::from_nanos(1)).await;
    writer.repost_turn_for_test().await;
    assert!(
        io.reads.load(Ordering::SeqCst) > reads,
        "first confirmation actually reads history"
    );
    assert_eq!(io.wire(), 0, "first pass never creates a duplicate");

    if restart {
        drop(writer);
        let hook = default_hook(&harness, pool.clone(), &io);
        writer = harness.writer().with_repost(Some(Box::new(hook)));
        let posted = writer.store().ledger().piece(0).unwrap();
        assert_eq!(posted.payload.capacity(), 0);
        assert_eq!(piece_of(posted), Some(key("proof")));
        let proof_key = unit("proof");
        let snapshot = delivery_evidence::local(
            harness._runtime.path(),
            CHANNEL,
            &[(proof_key.clone(), 0)],
            tokio::time::Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(snapshot.confirmed_post(&proof_key, 0, BOT), Some(1000));
        assert_eq!(writer.deliver(&proof).await, Step::Done);
        assert_eq!(harness.port.posts(), [proof_body, "one answer"]);
        writer.repost_turn_for_test().await;
        tokio::time::advance(FIRST_PASS_AFTER - Duration::from_nanos(1)).await;
        writer.repost_turn_for_test().await;
        assert_eq!(
            io.wire(),
            0,
            "restart cannot reuse the previous confirmation"
        );
        tokio::time::advance(Duration::from_nanos(1)).await;
        writer.repost_turn_for_test().await;
        assert_eq!(io.wire(), 0, "restart needs its own second pass");
    }
    tokio::time::advance(SECOND_PASS_AFTER - Duration::from_nanos(1)).await;
    writer.repost_turn_for_test().await;
    assert_eq!(io.wire(), 0, "second confirmation cannot grant early");
    tokio::time::advance(Duration::from_nanos(1)).await;
    writer.repost_turn_for_test().await;
    assert_eq!(
        io.wire(),
        usize::from(!found),
        "confirmed original means zero reposts; absent means exactly one"
    );
    assert!(io.reads.load(Ordering::SeqCst) > 0);
    assert_eq!(
        results(&pool, &answer).await.len(),
        if found { 1 } else { 2 }
    );
    assert_eq!(
        harness
            .port
            .history
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.content == "one answer")
            .count(),
        1
    );
    for _ in 0..3 {
        tokio::time::advance(FIRST_PASS_AFTER + SECOND_PASS_AFTER).await;
        writer.repost_turn_for_test().await;
        assert_eq!(
            writer.deliver(&piece("answer", "one answer")).await,
            Step::Done
        );
    }
    assert_eq!(
        io.wire(),
        usize::from(!found),
        "later turns and original replay cannot duplicate the answer"
    );
    let id = harness
        .port
        .history
        .lock()
        .unwrap()
        .iter()
        .find(|m| m.content == "one answer")
        .unwrap()
        .id;
    assert!(
        is_receipt(&pool, &answer, id).await,
        "the successful path records a shared receipt"
    );
    drop(writer);
    clock.abort();
    tokio::time::resume();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn always_on_first_post_confirmed_never_reposts_pg() {
    confirmation_case(true, false).await;
}

#[tokio::test]
async fn always_on_missing_post_reposts_once_at_confirmation_boundary_pg() {
    confirmation_case(false, false).await;
}

#[tokio::test]
async fn always_on_restart_requires_fresh_confirmation_before_one_repost_pg() {
    confirmation_case(false, true).await;
}

/// Idle channels share one 30 s PG check, discover remote admissions at 30 s, and wake on signals.
#[tokio::test]
async fn idle_repost_shares_30s_refresh_discovers_remote_admission_and_wakes_on_signal_pg() {
    use crate::logging::pg_census::test_access as census;
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::writer::actor::run_projecting;
    use crate::services::tui_o::writer::binding::ChannelBindingLog;
    use tokio::sync::watch;
    use tracing::instrument::WithSubscriber;

    let db = TestPostgresDb::create().await;
    let migrated = db.connect_and_migrate().await;
    let pool = census::census_pool(&db.database_url, 4).await;
    let (dispatch, acquires) = census::acquire_census();

    let open = |ch: u64| {
        let harness = Harness::build_channel(ch, |_| Vec::new());
        harness.gate.acquired();
        let io = Io::over(&harness.port);
        let io_for_hook = Arc::clone(&io);
        let sidecar = harness
            ._runtime
            .path()
            .join("repost")
            .join(format!("{ch}.jsonl"));
        let hook = ChannelTurn::new(
            Runner::new(pool.clone(), BOT, run_scope()),
            Box::new(move || Some(Arc::clone(&io_for_hook))),
            ch,
            sidecar,
        );
        let writer = harness.writer().with_repost(Some(Box::new(hook)));
        (harness, io, writer)
    };
    let (_h0, io0, mut w0) = open(CHANNEL);
    let (_h1, _io1, mut w1) = open(CHANNEL + 1);
    let (_h2, _io2, mut w2) = open(CHANNEL + 2);
    assert_eq!(
        w0.deliver(&piece("proof", "read permission")).await,
        Step::Done
    );

    let before = acquires("tui_o.repost");
    for w in [&mut w0, &mut w1, &mut w2] {
        w.repost_turn_for_test()
            .with_subscriber(dispatch.clone())
            .await;
    }
    assert_eq!(
        acquires("tui_o.repost") - before,
        3,
        "empty boot reads admitted_keys once each"
    );

    // 65 s (two 30 s windows) across 3 idle channels: 1 shared PG query per window = 2 total.
    let before = acquires("tui_o.repost");
    for _ in 0..65 {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::time::resume();
        for w in [&mut w0, &mut w1, &mut w2] {
            w.repost_turn_for_test()
                .with_subscriber(dispatch.clone())
                .await;
        }
    }
    assert_eq!(
        acquires("tui_o.repost") - before,
        2,
        "3 idle channels share 1 PG query per 30 s"
    );

    // Remote writer A admits a piece for CHANNEL with no local frontier change or wake to w0.
    let _remote = admitted(&pool, "remote-admit", "remote body").await;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(30)).await;
    tokio::time::resume();
    w0.repost_turn_for_test()
        .with_subscriber(dispatch.clone())
        .await;
    tokio::time::pause();
    tokio::time::advance(FIRST_PASS_AFTER + Duration::from_secs(1)).await;
    tokio::time::resume();
    w0.repost_turn_for_test()
        .with_subscriber(dispatch.clone())
        .await;
    assert!(
        io0.reads.load(Ordering::SeqCst) > 0,
        "remote admission must be discovered at the 30 s boundary and probed"
    );

    // Real run_projecting wake path: producer wake breaks the 30 s quiet window immediately.
    let ch_wake = CHANNEL + 3;
    let (_hw, _iow, writer_wake) = open(ch_wake);
    let bindings = Arc::new(ChannelBindingLog::new(ch_wake, ShadowProvider::Codex));
    let (stop_tx, stop_rx) = watch::channel(false);
    let (resumed_tx, _resumed_rx) = watch::channel(false);
    let (unsettled_tx, _unsettled_rx) = watch::channel(None);
    let boot_before = acquires("tui_o.repost");
    let handle = tokio::spawn(
        run_projecting(
            writer_wake,
            ShadowProvider::Codex,
            bindings,
            stop_rx,
            resumed_tx,
            unsettled_tx,
        )
        .with_subscriber(dispatch),
    );
    let mut waited = 0;
    while acquires("tui_o.repost") == boot_before && waited < 100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        waited += 1;
    }
    let after_boot = acquires("tui_o.repost");
    assert!(
        after_boot > boot_before,
        "actor boot runs initial repost turn"
    );
    crate::services::tui_o::store::wake_writer(ch_wake);
    let mut wake_waited = 0;
    while acquires("tui_o.repost") == after_boot && wake_waited < 100 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        wake_waited += 1;
    }
    assert!(
        acquires("tui_o.repost") > after_boot,
        "real producer wake must trigger immediate PG read before 30 s"
    );
    let _ = stop_tx.send(true);
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("actor stops cleanly")
        .unwrap();

    pool.close().await;
    migrated.close().await;
    db.drop().await;
}

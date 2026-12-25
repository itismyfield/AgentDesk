use super::*;
use crate::services::tui_o::repost::identity::piece_of;
use crate::services::tui_o::repost::io::probe::evidence::{FIRST_PASS_AFTER, SECOND_PASS_AFTER};
use crate::services::tui_o::repost::o_piece_attempts::AttemptResult;
use crate::services::tui_o::repost::o_piece_delivery::{
    Failure, Receipt, ReceiptMethod, ReceiptOutcome, record_receipt,
};
use crate::services::tui_o::repost::runner::ChannelTurn;
use crate::services::tui_o::shadow::{ShadowProvider, SourceId};
use crate::services::tui_o::store::ledger::confirmed_post;
use crate::services::tui_o::writer::actor::{Actor, POLL_INTERVAL, run_projecting};
use crate::services::tui_o::writer::binding::{BindingCause, BindingEvent, BindingTarget};
use crate::services::tui_o::writer::pieces::UnitDeriver;
use crate::services::tui_o::writer::rotation::Sources;
use crate::services::tui_o::writer::test_support::transition::{started, transcript};
use crate::services::tui_o::writer::test_support::{
    Alarms, FakeBindings, FakeLease, Reply, Writer, append, append_restart_end, bound, ledger_path,
    row,
};
use std::collections::VecDeque;
use std::fs;
use std::time::Duration;
use tokio::sync::watch;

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

#[derive(PartialEq)]
enum Restart {
    No,
    WithSpool,
    AfterGc,
    SameActorGc,
    InflightGc,
}

const TURN_END: &[u8] = b"{\"type\":\"system\",\"subtype\":\"stop_hook_summary\"}\n";

fn spool_segments(harness: &Harness) -> Vec<std::path::PathBuf> {
    let dir = ledger_path(harness).with_file_name(crate::services::tui_o::store::SPOOL_DIR);
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "seg"))
        .collect()
}

async fn collect_between_confirmations(
    harness: &Harness,
    actor: &mut Actor<FakePort, Arc<FakeLease>, Alarms, FakeBindings>,
    bindings: &Arc<FakeBindings>,
    old: &SourceId,
) {
    let segments = || spool_segments(harness);
    let [old_copy]: [_; 1] = segments().try_into().unwrap();
    let (_, latest) = transcript(&old.path, "latest.jsonl", "next", TURN_END);
    bindings.commit(bound(
        2,
        Some(old),
        BindingTarget::Source(latest.clone()),
        BindingCause::Clear,
        Some(old),
    ));
    actor
        .refresh_for_test(ShadowProvider::Claude)
        .await
        .unwrap();
    assert!(actor.read_sources_for_test().is_empty());
    assert!(actor.owed_for_test().is_empty());
    actor.collect_settled_for_test();
    assert_eq!(segments().len(), 2);
    assert!(old_copy.is_file());
    assert!(
        !actor
            .writer_mut_for_test()
            .store()
            .cursor(old)
            .unwrap()
            .retired
    );
    tokio::time::advance(Duration::from_secs(8 * 86400)).await;
    actor.collect_settled_for_test();
    let store = actor.writer_mut_for_test().store();
    assert_eq!(
        store.retained_segments(old),
        0,
        "aged historical copy must be collected"
    );
    assert!(!old_copy.try_exists().unwrap());
    assert_eq!(store.retained_segments(&latest), 1);
    assert_eq!(segments().len(), 1);
    assert_eq!(fs::read(&latest.path).unwrap(), TURN_END);
    assert!(!actor.writer_for_test().is_stopped());
}

async fn answer_receipts(pool: &PgPool) -> Vec<(i64, i64)> {
    sqlx::query_as(
        "SELECT message_id, author_id FROM o_piece_receipts WHERE channel_id = $1
         AND provider = 'claude' AND native_key = 'answer:0'
         AND kind = 'body' AND piece_index = 0 ORDER BY message_id",
    )
    .bind(CHANNEL.to_string())
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn first_confirmation(writer: &mut Writer, pool: &PgPool, io: &Io) -> PieceKey {
    writer.repost_turn_for_test().await;
    let answer = key("answer:0");
    assert!(
        load(pool, &answer).await.unwrap().is_some(),
        "default path admits the uncertain original"
    );
    assert_eq!(
        results(pool, &answer).await,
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
    answer
}

async fn confirmation_case(found: bool, restart: Restart) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (harness, path, old, bindings) = started(b"");
    harness.port.use_fast_settlement();
    let io = Io::over(&harness.port);
    let hook = default_hook(&harness, pool.clone(), &io);
    let mut writer = harness.writer().with_repost(Some(Box::new(hook)));
    let proof_body = "read permission\n\"확인\"";
    let provider = ShadowProvider::Claude;
    let reader = || Sources::new(CHANNEL, provider, bindings.clone());
    let mut sources = reader();
    let mut deriver = UnitDeriver::new(CHANNEL, provider);
    let mut owed = VecDeque::new();
    sources
        .resume(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    sources.follow(&mut writer).unwrap();
    let original_bytes = [
        row("proof", proof_body),
        row("answer", "one answer"),
        TURN_END.to_vec(),
    ]
    .concat();
    append(&path, &original_bytes);
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    let [proof, original]: [_; 2] = Vec::from(owed).try_into().unwrap();
    if restart == Restart::InflightGc {
        drop(writer);
        let [segment]: [_; 1] = spool_segments(&harness).try_into().unwrap();
        fs::File::open(segment)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(8 * 86400))
            .unwrap();
        let hook = default_hook(&harness, pool.clone(), &io);
        writer = harness.writer().with_repost(Some(Box::new(hook)));
    }
    assert_eq!(writer.deliver(&proof).await, Step::Done);
    let posted = writer.store().ledger().piece(0).unwrap();
    assert_eq!(posted.payload.capacity(), 0);
    assert_eq!(piece_of(posted), Some(key("proof:0")));
    harness.port.replies.lock().unwrap().push_back(if found {
        Reply::CreatedUnseen
    } else {
        Reply::Unsent
    });
    harness.port.unreadable.store(true, Ordering::SeqCst);
    assert_eq!(writer.deliver(&original).await, Step::Done);
    drop(original);
    harness.port.unreadable.store(false, Ordering::SeqCst);
    let same_actor_gc = restart == Restart::SameActorGc;
    let original_id = if same_actor_gc && found {
        let history = harness.port.history.lock().unwrap();
        let original = history.iter().find(|m| m.content == "one answer").unwrap();
        io.hidden_message.store(original.id, Ordering::SeqCst);
        Some(original.id)
    } else {
        None
    };

    tokio::time::pause();
    // Keep PG I/O from advancing the paused clock to its connection timeout.
    let clock = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    if restart == Restart::InflightGc {
        drop((sources, deriver));
        inflight_cleanup(&harness, writer, &pool, &io, &bindings, &old).await;
        clock.abort();
        tokio::time::resume();
        pool.close().await;
        db.drop().await;
        return;
    }
    let mut actor = Actor::new_for_test(writer, deriver, sources, bindings.clone());
    let answer = first_confirmation(actor.writer_mut_for_test(), &pool, &io).await;

    let offline = path.with_extension("offline");
    if same_actor_gc || restart == Restart::AfterGc {
        let admitted = load(&pool, &answer).await.unwrap().unwrap();
        assert_eq!(admitted.key, answer);
        assert_eq!(admitted.payload, "one answer");
        assert!(answer_receipts(&pool).await.is_empty());
        let after_first_pass = io.reads.load(Ordering::SeqCst);
        collect_between_confirmations(&harness, &mut actor, &bindings, &old).await;
        assert_eq!(load(&pool, &answer).await.unwrap(), Some(admitted));
        assert!(answer_receipts(&pool).await.is_empty());
        assert_eq!(
            results(&pool, &answer).await,
            [Some(AttemptResult::Uncertain)]
        );
        assert_eq!(io.reads.load(Ordering::SeqCst), after_first_pass);
        assert_eq!(io.wire(), 0);
        assert_eq!(fs::read(&path).unwrap(), original_bytes);
        if same_actor_gc {
            io.hidden_message.store(0, Ordering::SeqCst);
        }
    }
    if matches!(restart, Restart::AfterGc | Restart::WithSpool) {
        drop(actor);
        if restart == Restart::AfterGc {
            fs::rename(&path, &offline).unwrap();
        }
        let hook = default_hook(&harness, pool.clone(), &io);
        let mut writer = harness.writer().with_repost(Some(Box::new(hook)));
        if restart == Restart::AfterGc {
            let mut restored = VecDeque::new();
            reader()
                .resume(
                    &mut writer,
                    &mut UnitDeriver::new(CHANNEL, provider),
                    &mut restored,
                )
                .unwrap();
            assert!(restored.is_empty());
            assert_eq!(writer.store().retained_segments(&old), 0);
        }
        let posted = writer.store().ledger().piece(0).unwrap();
        assert_eq!(posted.payload.capacity(), 0);
        assert_eq!(piece_of(posted), Some(key("proof:0")));
        let proof_key = unit("proof:0");
        let proof_piece = (proof_key, 0);
        assert_eq!(
            confirmed_post(harness._runtime.path(), CHANNEL, &proof_piece, BOT),
            Some(1000)
        );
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
        actor = Actor::new_for_test(
            writer,
            UnitDeriver::new(CHANNEL, provider),
            reader(),
            bindings.clone(),
        );
    }
    let writer = actor.writer_mut_for_test();
    if !same_actor_gc {
        tokio::time::advance(SECOND_PASS_AFTER - Duration::from_nanos(1)).await;
        writer.repost_turn_for_test().await;
        assert_eq!(io.wire(), 0, "second confirmation cannot grant early");
        tokio::time::advance(Duration::from_nanos(1)).await;
    }
    let before_second_pass = io.reads.load(Ordering::SeqCst);
    writer.repost_turn_for_test().await;
    if same_actor_gc {
        assert!(io.reads.load(Ordering::SeqCst) > before_second_pass);
    }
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
            writer.deliver(&piece("answer:0", "one answer")).await,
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
    if same_actor_gc {
        assert_eq!(answer_receipts(&pool).await, [(id as i64, BOT as i64)]);
        assert_eq!(
            results(&pool, &answer).await,
            if found {
                vec![Some(AttemptResult::Uncertain)]
            } else {
                vec![Some(AttemptResult::Uncertain), Some(AttemptResult::Created)]
            }
        );
        if let Some(original) = original_id {
            assert_eq!(id, original);
        }
        assert_eq!(harness.port.posts(), [proof_body, "one answer"]);
        let bodies = io.bodies.lock().unwrap();
        assert_eq!(bodies.len(), usize::from(!found));
        assert!(bodies.iter().all(|body| body["content"] == "one answer"));
        let history = harness.port.history.lock().unwrap();
        let shown: Vec<_> = history
            .iter()
            .map(|m| (m.author_id, m.content.as_str()))
            .collect();
        assert_eq!(shown, [(BOT, proof_body), (BOT, "one answer")]);
    }
    assert!(
        is_receipt(&pool, &answer, id).await,
        "the successful path records a shared receipt"
    );
    if restart == Restart::AfterGc {
        assert_eq!(
            results(&pool, &answer).await,
            [Some(AttemptResult::Uncertain), Some(AttemptResult::Created)]
        );
        assert_eq!(harness.port.posts(), [proof_body, "one answer"]);
        assert!(!path.try_exists().unwrap());
        fs::rename(&offline, &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original_bytes);
        assert_eq!(
            fs::read(path.with_file_name("latest.jsonl")).unwrap(),
            TURN_END
        );
    }
    drop(actor);
    clock.abort();
    tokio::time::resume();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn always_on_first_post_confirmed_never_reposts_pg() {
    confirmation_case(true, Restart::No).await;
}

#[tokio::test]
async fn always_on_missing_post_reposts_once_at_confirmation_boundary_pg() {
    confirmation_case(false, Restart::No).await;
}

#[tokio::test]
async fn always_on_restart_requires_fresh_confirmation_before_one_repost_pg() {
    confirmation_case(false, Restart::WithSpool).await;
}

#[tokio::test]
async fn seven_day_cleanup_then_restart_reposts_missing_piece_once_from_ledger_pg() {
    confirmation_case(false, Restart::AfterGc).await;
}

#[tokio::test]
async fn same_actor_spool_cleanup_between_confirmations_preserves_the_answer_pg() {
    for found in [true, false] {
        confirmation_case(found, Restart::SameActorGc).await;
    }
}

async fn wall_wait<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    let started = std::time::Instant::now();
    tokio::pin!(future);
    loop {
        tokio::select! {
            result = &mut future => return result,
            () = tokio::task::yield_now() => {
                assert!(started.elapsed() < crate::test_support::wait::WAIT_CAP, "{what}");
            }
        }
    }
}

async fn inflight_cleanup(
    harness: &Harness,
    mut writer: Writer,
    pool: &PgPool,
    io: &Arc<Io>,
    bindings: &Arc<FakeBindings>,
    old: &SourceId,
) {
    use crate::services::tui_o::store::wake_writer;

    let [old_copy]: [_; 1] = spool_segments(harness).try_into().unwrap();
    let answer = first_confirmation(&mut writer, pool, io).await;
    let admitted = load(pool, &answer).await.unwrap().unwrap();
    assert_eq!(admitted.payload, "one answer");
    tokio::time::advance(SECOND_PASS_AFTER - Duration::from_nanos(1)).await;
    writer.repost_turn_for_test().await;
    assert_eq!(io.wire(), 0, "second confirmation cannot grant early");
    io.hold.store(true, Ordering::SeqCst);
    tokio::time::advance(Duration::from_nanos(1)).await;

    let (stop, stopped) = watch::channel(false);
    let (resumed, mut running) = watch::channel(false);
    let actor = tokio::spawn(run_projecting(
        writer,
        ShadowProvider::Claude,
        bindings.clone(),
        stopped,
        resumed,
        watch::channel(None).0,
    ));
    wall_wait("second confirmation entered transport", async {
        let _ = running.wait_for(|ready| *ready).await.unwrap();
        wake_writer(CHANNEL);
        io.waiting.notified().await;
    })
    .await;
    assert_eq!(io.active.load(Ordering::SeqCst), 1);
    assert_eq!(io.wire(), 1);
    assert_eq!(io.bodies.lock().unwrap()[0]["content"], "one answer");
    let checkpoint = harness.store.peek_binding_checkpoint(CHANNEL).unwrap();
    assert_eq!(checkpoint, Some(1));

    let (_, latest) = transcript(&old.path, "latest.jsonl", "next", TURN_END);
    bindings.commit(bound(
        2,
        Some(old),
        BindingTarget::Source(latest.clone()),
        BindingCause::Clear,
        Some(old),
    ));
    wake_writer(CHANNEL);
    tokio::task::yield_now().await;
    assert!(answer_receipts(pool).await.is_empty());
    assert!(!actor.is_finished());
    assert_eq!(io.active.load(Ordering::SeqCst), 1);
    assert_eq!(
        harness.store.peek_binding_checkpoint(CHANNEL).unwrap(),
        checkpoint
    );
    assert!(
        old_copy.is_file(),
        "collection must wait for the in-flight response"
    );

    io.hold.store(false, Ordering::SeqCst);
    io.release.notify_one();
    wall_wait("deferred replacement captured after response", async {
        while !harness.store.peek_cursors(CHANNEL).is_ok_and(|cursors| {
            cursors.iter().any(|cursor| {
                cursor.source == latest && cursor.captured_through == TURN_END.len() as u64
            })
        }) {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(io.active.load(Ordering::SeqCst), 0);
    assert_eq!(
        harness.store.peek_binding_checkpoint(CHANNEL).unwrap(),
        Some(2)
    );
    assert_eq!(answer_receipts(pool).await.len(), 1);
    wake_writer(CHANNEL);
    wall_wait("old spool collected by the still-running actor", async {
        while old_copy.try_exists().unwrap() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(!actor.is_finished());
    assert_eq!(fs::read(&latest.path).unwrap(), TURN_END);

    for _ in 0..3 {
        let _ = running.borrow_and_update();
        wake_writer(CHANNEL);
        wall_wait("actor processed next confirmation tick", running.changed())
            .await
            .unwrap();
        assert_eq!(io.wire(), 1);
    }
    stop.send_replace(true);
    assert!(
        wall_wait("actor stop after collection", actor)
            .await
            .unwrap()
            .is_none()
    );

    let hook = default_hook(harness, pool.clone(), io);
    let mut replay = harness.writer().with_repost(Some(Box::new(hook)));
    assert_eq!(replay.store().ledger().violation(), None);
    assert_eq!(replay.store().retained_segments(old), 0);
    assert_eq!(replay.store().retained_segments(&latest), 1);
    assert_eq!(
        replay.deliver(&piece("answer:0", "one answer")).await,
        Step::Done
    );
    replay.repost_turn_for_test().await;
    let history = harness.port.history.lock().unwrap().clone();
    let [proof, sent]: [_; 2] = history.try_into().unwrap();
    assert_eq!(proof.content, "read permission\n\"확인\"");
    assert_eq!(sent.content, "one answer");
    assert_eq!(sent.author_id, BOT);
    assert_eq!(answer_receipts(pool).await, [(sent.id as i64, BOT as i64)]);
    assert_eq!(
        results(pool, &answer).await,
        [Some(AttemptResult::Uncertain), Some(AttemptResult::Created)]
    );
    assert_eq!(io.wire(), 1);
    assert_eq!(io.bodies.lock().unwrap().len(), 1);
    assert_eq!(harness.port.posts(), [proof.content.as_str(), "one answer"]);
}

#[tokio::test]
async fn repost_inflight_source_cleanup_waits_for_response_and_keeps_receipt_pg() {
    confirmation_case(false, Restart::InflightGc).await;
}

/// Idle channels share one 30 s PG check, discover remote admissions at 30 s, and wake on signals.
#[tokio::test]
async fn idle_repost_shares_30s_refresh_discovers_remote_admission_and_wakes_on_signal_pg() {
    use crate::logging::pg_census::test_access as census;
    use crate::services::tui_o::writer::binding::ChannelBindingLog;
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

fn downgrade_spool_to_v8(harness: &Harness) {
    let dir = ledger_path(harness).with_file_name(crate::services::tui_o::store::SPOOL_DIR);
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "seg") {
            continue;
        }
        let bytes = fs::read(&path).unwrap();
        let split = bytes.iter().position(|byte| *byte == b'\n').unwrap();
        let mut header: serde_json::Value = serde_json::from_slice(&bytes[..split]).unwrap();
        header["identity_version"] = 8.into();
        let mut rewritten = serde_json::to_vec(&header).unwrap();
        rewritten.extend_from_slice(&bytes[split..]);
        fs::write(path, rewritten).unwrap();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Thought {
    Ended,
    UnlabelledV8,
    EndedInUncapturedTail,
    ProcessDied,
    SharesAnAnswersKey,
    HandedOver,
}

async fn end_process_as_the_second_confirmation_falls_due(
    harness: &Harness,
    writer: Writer,
    bindings: &Arc<FakeBindings>,
    pool: &PgPool,
    io: &Arc<Io>,
    path: &std::path::Path,
    binding: &BindingEvent,
) {
    let (stop, stopped) = watch::channel(false);
    let (resumed, mut resumption) = watch::channel(false);
    let actor = tokio::spawn(run_projecting(
        writer,
        ShadowProvider::Claude,
        bindings.clone(),
        stopped,
        resumed,
        watch::channel(None).0,
    ));
    resumption.wait_for(|resumed| *resumed).await.unwrap();
    append_restart_end(harness, path, binding, None);
    tokio::time::advance(SECOND_PASS_AFTER).await;
    let started = std::time::Instant::now();
    while io.wire() == 0
        && load(pool, &key("thought:0"))
            .await
            .unwrap()
            .unwrap()
            .failure
            != Some(Failure::Excluded)
    {
        assert!(started.elapsed() < Duration::from_secs(30));
        assert!(!actor.is_finished());
        tokio::time::advance(POLL_INTERVAL).await;
    }
    stop.send_replace(true);
    while !actor.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(30));
        tokio::time::advance(POLL_INTERVAL).await;
    }
    assert!(actor.await.unwrap().is_none());
}

async fn unconfirmed_thought_case(case: Thought) {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (harness, path, _, bindings) = started(b"");
    harness.port.use_fast_settlement();
    let io = Io::over(&harness.port);
    let hooked = |harness: &Harness| {
        let hook = default_hook(harness, pool.clone(), &io);
        harness.writer().with_repost(Some(Box::new(hook)))
    };
    let resumed = || {
        let mut writer = hooked(&harness);
        let mut sources = Sources::new(CHANNEL, ShadowProvider::Claude, bindings.clone());
        let mut deriver = UnitDeriver::new(CHANNEL, ShadowProvider::Claude);
        let mut owed = VecDeque::new();
        sources
            .resume(&mut writer, &mut deriver, &mut owed)
            .unwrap();
        sources.follow(&mut writer).unwrap();
        (writer, sources, deriver, owed)
    };
    let mut thinking = serde_json::to_vec(&serde_json::json!({
        "type": "assistant", "uuid": "u-thinking", "apiBlockIndex": 0,
        "message": {"id": "thought", "content": [{"type": "thinking", "thinking": "생각"}]},
    }))
    .unwrap();
    thinking.push(b'\n');
    let mut rows = vec![row("proof", "read permission")];
    if case == Thought::ProcessDied {
        let mut prompt = serde_json::to_vec(&serde_json::json!({
            "type": "user", "uuid": "prompt", "message": {"role": "user", "content": "질문"},
        }))
        .unwrap();
        prompt.push(b'\n');
        rows.insert(0, prompt);
    }
    if case == Thought::SharesAnAnswersKey {
        rows.push(row("thought", "-# 💭 생각\n생각"));
    }
    rows.extend([thinking, row("answer", "one answer")]);
    if !matches!(case, Thought::EndedInUncapturedTail | Thought::ProcessDied) {
        rows.push(TURN_END.to_vec());
    }
    let (mut writer, mut sources, mut deriver, mut owed) = resumed();
    append(&path, &rows.concat());
    sources
        .capture(&mut writer, &mut deriver, &mut owed)
        .unwrap();
    if case == Thought::UnlabelledV8 {
        drop((writer, sources, deriver));
        downgrade_spool_to_v8(&harness);
        (writer, sources, deriver, owed) = resumed();
    }
    let [proof, thought, answer]: [_; 3] = Vec::from(owed).try_into().unwrap();
    assert_eq!(writer.deliver(&proof).await, Step::Done);
    harness
        .port
        .replies
        .lock()
        .unwrap()
        .push_back(Reply::Unsent);
    harness.port.unreadable.store(true, Ordering::SeqCst);
    assert_eq!(writer.deliver(&thought).await, Step::Done);
    harness.port.unreadable.store(false, Ordering::SeqCst);
    assert_eq!(writer.deliver(&answer).await, Step::Done);
    drop((writer, sources, deriver));

    tokio::time::pause();
    let clock = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    let mut writer = hooked(&harness);
    writer.repost_turn_for_test().await;
    tokio::time::advance(FIRST_PASS_AFTER).await;
    writer.repost_turn_for_test().await;
    if case == Thought::EndedInUncapturedTail {
        append(&path, TURN_END);
    }
    if case == Thought::ProcessDied {
        let mut binding = bindings.events.lock().unwrap()[0].clone();
        binding.execution_nonce = "e".repeat(32);
        bindings.events.lock().unwrap()[0] = binding.clone();
        end_process_as_the_second_confirmation_falls_due(
            &harness, writer, &bindings, &pool, &io, &path, &binding,
        )
        .await;
        writer = hooked(&harness);
    } else {
        tokio::time::advance(SECOND_PASS_AFTER).await;
        writer.repost_turn_for_test().await;
    }
    assert!(load(&pool, &key("thought:0")).await.unwrap().is_some());
    assert!(io.reads.load(Ordering::SeqCst) > 0);
    let excluded = writer
        .store()
        .ledger()
        .excluded(&unit("thought:0"))
        .map(str::to_owned);
    if case == Thought::SharesAnAnswersKey {
        assert_eq!(excluded, None);
        assert_eq!(io.wire(), 1, "an answer is posted again");
    } else {
        assert_eq!(io.wire(), 0, "an ended turn's thought is not posted again");
        assert_eq!(excluded.as_deref(), Some("stale_backlog"));
    }
    drop(writer);
    if case == Thought::HandedOver {
        let successor = Harness::new();
        successor.gate.acquired();
        let mut writer = hooked(&successor);
        assert_eq!(
            writer.deliver(&piece("proof-b", "read permission")).await,
            Step::Done
        );
        writer.repost_turn_for_test().await;
        for pass in [FIRST_PASS_AFTER, SECOND_PASS_AFTER] {
            tokio::time::advance(pass).await;
            writer.repost_turn_for_test().await;
        }
        assert_eq!(io.wire(), 0, "the next holder does not post it either");
    }
    clock.abort();
    tokio::time::resume();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn restart_excludes_an_ended_turns_unconfirmed_thought_instead_of_reposting_it_pg() {
    unconfirmed_thought_case(Thought::Ended).await;
}

#[tokio::test]
async fn restart_excludes_unlabelled_v8_thought_pg() {
    unconfirmed_thought_case(Thought::UnlabelledV8).await;
}

#[tokio::test]
async fn restart_excludes_thought_ended_in_uncaptured_tail_pg() {
    unconfirmed_thought_case(Thought::EndedInUncapturedTail).await;
}

#[tokio::test]
async fn restart_excludes_thought_whose_process_died_before_capture_pg() {
    unconfirmed_thought_case(Thought::ProcessDied).await;
}

#[tokio::test]
async fn restart_preserves_answer_on_same_plan_thought_collision_pg() {
    unconfirmed_thought_case(Thought::SharesAnAnswersKey).await;
}

#[tokio::test]
async fn excluded_thought_stays_excluded_after_writer_handoff_pg() {
    unconfirmed_thought_case(Thought::HandedOver).await;
}

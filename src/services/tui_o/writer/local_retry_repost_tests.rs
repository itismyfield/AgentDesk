use super::*;

use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::writer::AlarmSink;
use crate::services::tui_o::writer::actor::{POLL_INTERVAL, run_channel_at};
use crate::services::tui_o::writer::confirm::SETTLE_DEADLINE;
use crate::services::tui_o::writer::local_retry::LOCAL_RETRY_DELAY;
use crate::services::tui_o::writer::test_support::{Alarms, FakeLease, startup_log};
use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};
use tokio::time::Instant;

struct PollObserver {
    alarms: Alarms,
    tended: watch::Sender<Option<Instant>>,
}

impl AlarmSink for PollObserver {
    fn raise(&self, channel: u64, alarm: WriterAlarm) {
        self.alarms.raise(channel, alarm);
    }

    fn reconcile_reader_count(&self, channel: u64, count: usize) {
        self.alarms.reconcile_reader_count(channel, count);
        // Source tending follows the delivery and re-post decision in each poll.
        self.tended.send_replace(Some(Instant::now()));
    }
}

type ObservedWriter = ChannelWriter<FakePort, Arc<FakeLease>, PollObserver>;

async fn advance_to_poll(tended: &watch::Receiver<Option<Instant>>, at: Instant) {
    let delay = at
        .checked_duration_since(Instant::now())
        .expect("target poll time has not passed");
    tokio::time::advance(delay).await;
    poll_within(
        async || {
            // Keep the runtime runnable while PG responds so the clock stays at this poll.
            while *tended.borrow() != Some(at) {
                tended.has_changed().expect("writer is still running");
                tokio::task::yield_now().await;
            }
            Ok(())
        },
        Duration::from_secs(5),
        "writer tended sources after the re-post decision",
    )
    .await
    .unwrap();
}

struct ReadyPg {
    runner: Runner,
    pool: PgPool,
    key: PieceKey,
    io: Arc<Io>,
    armed: bool,
    turns: Arc<AtomicUsize>,
}

impl RepostHook<ObservedWriter> for ReadyPg {
    fn original(&mut self, _: u64, _: PieceRecord) -> Turned<'_, OriginalGate> {
        self.armed = true;
        Box::pin(std::future::ready(OriginalGate::SendLocal))
    }
    fn receipts(
        &mut self,
    ) -> Turned<'_, crate::services::tui_o::repost::projection::ReceiptOverlay> {
        Box::pin(std::future::ready(
            crate::services::tui_o::repost::projection::ReceiptOverlay::Disabled,
        ))
    }
    fn turn<'a>(&'a mut self, writer: &'a mut ObservedWriter) -> Turned<'a, ()> {
        Box::pin(async move {
            if !self.armed {
                return;
            }
            self.turns.fetch_add(1, Ordering::SeqCst);
            writer.set_live(true);
            let intent = evidence(&self.pool, &self.key).await;
            let grant = self.runner.try_next_dispatch(writer, intent).await.unwrap();
            let Admission::Granted { permit, lease } = grant else {
                panic!("ready PG work must dispatch");
            };
            dispatch::start(writer, permit, lease, &*self.io)
                .await
                .finish(writer, &self.pool)
                .await
                .unwrap();
            self.armed = false;
        })
    }
}

#[tokio::test]
async fn local_retry_not_found_poll_holds_ready_pg_and_following_ordinary_work_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for following in [false, true] {
        let (harness, path, _) = switched_over(b"");
        harness.gate.acquired();
        harness.port.say(BOT + 1, "readable");
        harness
            .port
            .replies
            .lock()
            .unwrap()
            .push_back(Reply::Unsent);
        let key = admitted(&pool, &format!("ready-{following}"), "PG piece").await;
        let io = Io::over(&harness.port);
        let turns = Arc::new(AtomicUsize::new(0));
        let hook = ReadyPg {
            runner: Runner::new(pool.clone(), BOT, run_scope()),
            pool: pool.clone(),
            key,
            io: io.clone(),
            armed: false,
            turns: turns.clone(),
        };
        let (tended, mut polls) = watch::channel(None);
        let alarms = PollObserver {
            alarms: harness.alarms.clone(),
            tended,
        };
        let bindings = startup_log(&mut harness.writer());
        let writer = ChannelWriter::new(
            harness.channel(),
            harness.gate.clone(),
            harness.port.clone(),
            harness.lease.clone(),
            alarms,
        )
        .with_repost(Some(Box::new(hook)));
        append(&path, &row("root", "local payload"));
        if following {
            append(&path, &row("following", "following"));
        }
        tokio::time::pause();
        let started = Instant::now();
        // The ledger stamps outcomes with wall UTC. Leave room for virtual settlement before it.
        let utc = Utc::now() - chrono::Duration::from_std(SETTLE_DEADLINE).unwrap();
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(run_channel_at(
            writer,
            ShadowProvider::Claude,
            bindings,
            stopped,
            utc,
        ));
        let serial = await_within(
            async {
                loop {
                    polls.changed().await.expect("writer is still running");
                    if let Some(serial) =
                        harness
                            .alarms
                            .raised
                            .lock()
                            .unwrap()
                            .iter()
                            .find_map(|alarm| match alarm {
                                WriterAlarm::NotFound { serial } => Some(*serial),
                                _ => None,
                            })
                    {
                        break serial;
                    }
                }
            },
            SETTLE_DEADLINE + POLL_INTERVAL * 4,
        )
        .await;
        let store = harness.channel();
        let record = store.ledger().piece(serial).expect("settled local piece");
        assert_eq!(record.outcome, Some(PieceOutcome::NotFound));
        let settled = record
            .outcome_at
            .expect("ledger recorded the settlement time");
        let due = started + (settled - utc).to_std().unwrap() + LOCAL_RETRY_DELAY;
        assert_eq!(harness.port.posts(), ["local payload"]);
        assert_eq!(
            (turns.load(Ordering::SeqCst), io.wire()),
            (0, 0),
            "same NotFound poll"
        );
        let tick = Duration::from_millis(1);
        let before = due - tick;
        advance_to_poll(&polls, before).await;
        assert_eq!(
            (turns.load(Ordering::SeqCst), io.wire()),
            (0, 0),
            "delay blocks PG"
        );
        assert_eq!(harness.port.posts(), ["local payload"]);
        // The next poll's sleep can round up to the next millisecond.
        advance_to_poll(&polls, before + POLL_INTERVAL + tick).await;
        assert_eq!(io.wire(), 1);
        let posts = harness.port.posts();
        assert_eq!(&posts[..2], ["local payload", "local payload"]);
        if following {
            assert_eq!(posts[2], "following");
        }
        await_within(halt(stop, task), WAIT_CAP).await;
        tokio::time::resume();
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn local_retry_real_hook_durable_intent_returns_to_repost_owner_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;

    let harness = Harness::new();
    harness.gate.acquired();
    let io = Io::over(&harness.port);
    let hook = turn(&harness, pool.clone(), &io);
    let mut writer = harness.writer().with_repost(Some(Box::new(hook)));
    assert_eq!(
        writer.deliver(&piece("scope-owner", "payload")).await,
        Step::Done
    );
    assert_eq!(writer.store().ledger().piece(0).unwrap().local_retry, None);
    let log = ProvenanceLog::open(&sidecar(&harness)).unwrap();
    assert!(log.state().intent_for_test(0).is_some());
    assert_eq!((io.reads.load(Ordering::SeqCst), io.wire()), (0, 0));

    pool.close().await;
    db.drop().await;
}

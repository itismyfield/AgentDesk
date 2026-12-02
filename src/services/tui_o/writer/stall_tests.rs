//! A deferred channel whose Legacy stays behind, driven through the real host: O starts at the
//! source's end after delivery stops progressing; marker and capture activity do not reset it.

use super::test_override::ChannelsGuard;
use super::*;
use crate::services::tui_o::writer::adoption::LegacyEpoch;

const MINUTE: Duration = Duration::from_secs(60);

/// Legacy's relay with a cursor, frontier and redrive epoch the test moves.
struct Behind {
    path: PathBuf,
    cursor: Mutex<LegacyCursor>,
    frontier: Mutex<Option<u64>>,
    reconnects: AtomicU64,
    tail: AtomicBool,
}

impl Behind {
    fn at(&self, offset: u64) {
        let path = self.path.clone();
        *self.cursor.lock().unwrap() = LegacyCursor::Bound { path, offset };
    }
}

impl LegacyView for Behind {
    fn started(&self) -> bool {
        true
    }

    fn cursor(&self, _: &str) -> LegacyCursor {
        self.cursor.lock().unwrap().clone()
    }

    fn frontier(&self, _: u64, _: &str, _: u64) -> Option<u64> {
        *self.frontier.lock().unwrap()
    }

    fn tail_running(&self, _: &str) -> bool {
        self.tail.load(Ordering::SeqCst)
    }

    fn epoch(&self, _: u64) -> LegacyEpoch {
        let reconnects = self.reconnects.load(Ordering::SeqCst);
        LegacyEpoch {
            reconnects,
            ..LegacyEpoch::default()
        }
    }
}

/// A selected channel whose transcript holds `body` and whose Legacy reads it from `cursor` with
/// its delivered frontier at `frontier`; the gateway reports `custody`.
struct Stalled {
    harness: Harness,
    path: PathBuf,
    io: Arc<TestIo>,
    legacy: Arc<Behind>,
    ready: Arc<Readiness>,
    selected: Option<ChannelsGuard>,
}

impl Stalled {
    fn new(body: &[u8], cursor: u64, frontier: Option<u64>, custody: Custody) -> Self {
        let (harness, path) = fresh(startup);
        append(&path, body);
        harness.gate.acquired();
        let selected = Some(test_override::force_candidates(&[(CHANNEL, ClaudeTui)]));
        let io = TestIo::over(&harness);
        let legacy = Arc::new(Behind {
            path: path.clone(),
            cursor: Mutex::new(LegacyCursor::Unbound),
            frontier: Mutex::new(frontier),
            reconnects: AtomicU64::default(),
            tail: AtomicBool::default(),
        });
        legacy.at(cursor);
        *io.legacy.lock().unwrap() = Some(Arc::clone(&legacy) as Arc<dyn LegacyView>);
        *io.custody.lock().unwrap() = Ok(custody);
        let ready = Arc::new(Readiness::default());
        Self {
            harness,
            path,
            io,
            legacy,
            ready,
            selected,
        }
    }

    /// A closed turn Legacy never delivered, behind an inflight row; Legacy read all of it.
    fn dead_tail() -> Self {
        let body = [row("m0", "undelivered"), closed()].concat();
        Self::new(&body, body.len() as u64, Some(0), Custody::Row)
    }

    fn start(&self) -> Vec<tokio::task::JoinHandle<()>> {
        start_host(&self.harness, &self.io, &self.ready)
    }

    fn len(&self) -> u64 {
        std::fs::metadata(&self.path).unwrap().len()
    }

    fn alarms(&self) -> Vec<(u64, WriterAlarm)> {
        self.io.alarms.0.lock().unwrap().clone()
    }

    fn assert_waiting(&self, why: &str) {
        assert_eq!(adoption(CHANNEL), Adoption::Deferred, "{why}");
        assert!(!self.harness.store.has_channel_dir(CHANNEL), "{why}");
        assert_eq!(self.alarms(), [], "{why}");
    }

    /// Committed at the source's end with `abandoned` reported once, and the next unit posted once.
    async fn assert_adopted_at_end(&self, abandoned: Option<u64>) {
        assert_eq!(
            adoption(CHANNEL),
            Adoption::Committed,
            "{:?}",
            self.alarms()
        );
        let init = self.harness.store.read_init(CHANNEL).unwrap().unwrap();
        let starts: Vec<_> = init.sources.iter().map(|s| s.delivery_start).collect();
        assert_eq!(starts, [self.len()], "O starts at the source's end");
        let source = init.sources[0].source_id.clone();
        let to = self.len();
        let reported = abandoned.map(|from| WriterAlarm::Abandoned { source, from, to });
        let reported: Vec<_> = reported.into_iter().map(|alarm| (CHANNEL, alarm)).collect();
        assert_eq!(self.alarms(), reported);
        append(&self.path, &row("m9", "next"));
        polls(3).await;
        assert_eq!(self.harness.port.posts(), ["next"]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_turn_opened_and_closed_during_the_stall_restarts_it() {
    let stalled = Stalled::dead_tail();
    let tasks = stalled.start();
    tokio::time::sleep(30 * MINUTE).await;
    append(&stalled.path, &row("m1", "again"));
    tokio::time::sleep(15 * MINUTE).await;
    stalled.assert_waiting("an open turn blocks the expired clock");
    append(&stalled.path, &closed());
    retried().await;
    stalled.assert_adopted_at_end(Some(0)).await;
    abort(tasks);
}

/// Legacy moves for one retry at 30 minutes while the source, cursor and frontier stand still:
/// the stall starts over from then and still ends in an adoption.
async fn stall_restarted_by(nudge: impl FnOnce(&Stalled), settle: impl FnOnce(&Stalled)) {
    let stalled = Stalled::dead_tail();
    let _tasks = stalled.start();
    tokio::time::sleep(30 * MINUTE).await;
    nudge(&stalled);
    tokio::time::sleep(Duration::from_secs(6)).await;
    settle(&stalled);
    tokio::time::sleep(39 * MINUTE).await;
    stalled.assert_waiting("the stall restarted");
    tokio::time::sleep(3 * MINUTE).await;
    stalled.assert_adopted_at_end(Some(0)).await;
}

async fn stall_not_restarted_by(nudge: impl FnOnce(&Stalled), settle: impl FnOnce(&Stalled)) {
    let stalled = Stalled::dead_tail();
    let tasks = stalled.start();
    tokio::time::sleep(30 * MINUTE).await;
    nudge(&stalled);
    tokio::time::sleep(Duration::from_secs(6)).await;
    settle(&stalled);
    tokio::time::sleep(9 * MINUTE).await;
    stalled.assert_waiting("marker activity did not shorten the wait");
    tokio::time::sleep(2 * MINUTE).await;
    stalled.assert_adopted_at_end(Some(0)).await;
    abort(tasks);
}

#[tokio::test(start_paused = true)]
async fn an_active_custody_seen_once_restarts_the_stall() {
    stall_not_restarted_by(
        |s| *s.io.custody.lock().unwrap() = Ok(Custody::Active),
        |s| *s.io.custody.lock().unwrap() = Ok(Custody::Row),
    )
    .await;
}

/// Legacy moves right before the lock of the adoption its stall ended in: nothing commits, and a
/// new stall from the move ends in an adoption reporting from `abandoned`.
async fn moved_before_the_lock(stalled: Stalled, nudge: fn(&Behind), abandoned: u64) {
    let legacy = Arc::clone(&stalled.legacy);
    let reached = hook_reached(Step::BeforeLock, move || nudge(&legacy));
    let _tasks = stalled.start();
    tokio::time::sleep(41 * MINUTE).await;
    assert!(
        reached.load(Ordering::SeqCst),
        "the stall ended in an adoption"
    );
    stalled.assert_waiting("Legacy moved before the lock");
    tokio::time::sleep(38 * MINUTE).await;
    stalled.assert_waiting("a new stall started");
    tokio::time::sleep(3 * MINUTE).await;
    stalled.assert_adopted_at_end(Some(abandoned)).await;
}

#[path = "stall_handoff_tests.rs"]
mod handoff;

use super::*;
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::tui_o::writer::activation::test_hook;
use tokio::time::Instant;

const SOFT: Duration = Duration::from_secs(40 * 60);
const TICK: Duration = Duration::from_secs(5);

fn candidate() -> Candidate {
    test_override::with_channels(|boot| boot.unwrap().candidate(CHANNEL).unwrap().clone())
}

async fn drained(condition: impl Fn() -> bool) {
    for _ in 0..2000 {
        if condition() {
            return;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        condition(),
        "the actual host did not finish its retry cycle"
    );
}

/// A runnable task prevents paused time from advancing while a pin awaits its blocking worker.
struct Clock {
    awake: tokio::task::JoinHandle<()>,
    start: Arc<Mutex<Option<Instant>>>,
    booted: Arc<AtomicBool>,
}

impl Clock {
    fn new() -> Self {
        let start = Arc::new(Mutex::new(None));
        let stamped = Arc::clone(&start);
        test_hook::set(CHANNEL, Step::DeferredStarted, move || {
            *stamped.lock().unwrap() = Some(Instant::now());
            Ok(())
        });
        let booted = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&booted);
        test_hook::set(CHANNEL, Step::DeferredTick, move || {
            seen.store(true, Ordering::SeqCst);
            Ok(())
        });
        let awake = tokio::spawn(async {
            loop {
                tokio::task::yield_now().await;
            }
        });
        Self {
            awake,
            start,
            booted,
        }
    }

    async fn started(&self) {
        drained(|| self.start.lock().unwrap().is_some() && self.booted.load(Ordering::SeqCst))
            .await;
        assert_eq!(adoption(CHANNEL), Adoption::Deferred);
    }

    async fn to(&self, target: Duration) {
        let start = self.start.lock().unwrap().unwrap();
        while start.elapsed() < target {
            let elapsed = start.elapsed();
            let remainder =
                Duration::from_nanos(u64::try_from(elapsed.as_nanos() % TICK.as_nanos()).unwrap());
            let to_tick = TICK - remainder;
            let step = to_tick.min(target - elapsed);
            let crosses_tick = step == to_tick;
            let waiting = adoption(CHANNEL) == Adoption::Deferred;
            let done = Arc::new(AtomicBool::new(false));
            if waiting && crosses_tick {
                let seen = Arc::clone(&done);
                test_hook::set(CHANNEL, Step::DeferredTick, move || {
                    seen.store(true, Ordering::SeqCst);
                    Ok(())
                });
            }
            tokio::time::advance(step).await;
            if waiting && crosses_tick {
                drained(|| done.load(Ordering::SeqCst) || adoption(CHANNEL) != Adoption::Deferred)
                    .await;
            } else {
                tokio::task::yield_now().await;
            }
        }
        assert_eq!(start.elapsed(), target, "the paused clock must not drift");
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.awake.abort();
        // A commit returns before the next Tick, leaving this clock's completion hook queued.
        // Consume it so the next fixture's bootstrap hook runs first.
        test_hook::run(CHANNEL, Step::DeferredTick).expect("clock completion hook cleanup");
    }
}

async fn finish(tasks: Vec<tokio::task::JoinHandle<()>>) {
    for task in &tasks {
        task.abort();
    }
    for task in tasks {
        let _ = task.await;
    }
}

#[tokio::test(start_paused = true)]
async fn appended_source_at_expiry_lock_refuses_once_without_restarting_the_clock() {
    if !isolated(concat!(
        module_path!(),
        "::appended_source_at_expiry_lock_refuses_once_without_restarting_the_clock"
    )) {
        return;
    }
    let stalled = Stalled::dead_tail();
    let clock = Clock::new();
    let tasks = stalled.start();
    clock.started().await;
    let path = stalled.path.clone();
    let reached = hook_reached(Step::BeforeLock, move || {
        append(&path, &[row("m1", "raced"), closed()].concat())
    });
    clock.to(SOFT).await;
    assert!(reached.load(Ordering::SeqCst));
    stalled.assert_waiting("the pinned source changed before its locked recheck");
    clock.to(SOFT + 4 * TICK).await;
    assert_eq!(
        adoption(CHANNEL),
        Adoption::Committed,
        "source stats do not restart delivery clocks"
    );
    drop(clock);
    stalled.assert_adopted_at_end(Some(0)).await;
    finish(tasks).await;
}

#[tokio::test(start_paused = true)]
async fn frontier_lost_or_misaligned_after_deferral_never_initializes_for_120_minutes() {
    if !isolated(concat!(
        module_path!(),
        "::frontier_lost_or_misaligned_after_deferral_never_initializes_for_120_minutes"
    )) {
        return;
    }
    for frontier in [None, Some(5)] {
        let stalled = Stalled::dead_tail();
        assert_ne!(std::fs::read(&stalled.path).unwrap()[4], b'\n');
        let clock = Clock::new();
        let tasks = stalled.start();
        clock.started().await;
        *stalled.legacy.frontier.lock().unwrap() = frontier;
        clock.to(120 * MINUTE).await;
        assert!(!stalled.harness.store.has_channel_dir(CHANNEL));
        assert!(stalled.harness.store.read_init(CHANNEL).unwrap().is_none());
        assert!(stalled.harness.port.posts().is_empty());
        assert_eq!(candidate().sends(), (0, 0));
        if frontier.is_none() {
            assert_eq!(adoption(CHANNEL), Adoption::Released);
            assert_eq!(
                stalled.alarms(),
                [(
                    CHANNEL,
                    WriterAlarm::Released {
                        detail:
                            "writer host: adoption held: the delivery record is not authoritative"
                                .into(),
                    },
                )]
            );
        } else {
            stalled.assert_waiting("a frontier inside a record stays invalid past both deadlines");
        }
        drop(clock);
        finish(tasks).await;
    }
}

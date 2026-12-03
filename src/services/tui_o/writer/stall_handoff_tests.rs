use super::*;
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::tui_o::cutover::claims_judged;
use crate::services::tui_o::ownership::GatewayOwnership;
use crate::services::tui_o::writer::activation::test_hook;
use crate::services::tui_o::writer::host::{FencedFacts, HostParts};
use tokio::time::Instant;
use tracing_subscriber::layer::SubscriberExt;

const SOFT: Duration = Duration::from_secs(40 * 60);
const HARD: Duration = Duration::from_secs(80 * 60);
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
async fn frontier_progress_restarts_both_clocks_at_the_observed_tick() {
    if !isolated(concat!(
        module_path!(),
        "::frontier_progress_restarts_both_clocks_at_the_observed_tick"
    )) {
        return;
    }
    let first = row("m0", "delivered late");
    let body = [first.clone(), row("m1", "undelivered"), closed()].concat();
    let stalled = Stalled::new(&body, body.len() as u64, Some(0), Custody::Row);
    let clock = Clock::new();
    let tasks = stalled.start();
    clock.started().await;
    clock.to(30 * MINUTE - TICK).await;
    *stalled.legacy.frontier.lock().unwrap() = Some(first.len() as u64);
    clock.to(30 * MINUTE).await;
    clock.to(70 * MINUTE - TICK).await;
    stalled.assert_waiting("frontier movement restarted the clock");
    clock.to(70 * MINUTE).await;
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
    clock.to(70 * MINUTE + TICK).await;
    drop(clock);
    stalled
        .assert_adopted_at_end(Some(first.len() as u64))
        .await;
    finish(tasks).await;
}

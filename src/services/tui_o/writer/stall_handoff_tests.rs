use super::*;
use crate::services::tui_o::channel_policy::Candidate;
use crate::services::tui_o::writer::activation::test_hook;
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

fn fence_calls(io: &TestIo) -> usize {
    io.calls()
        .iter()
        .filter(|call| **call == ("fence", CHANNEL))
        .count()
}

#[derive(Clone, Default)]
struct HandoffLog(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for HandoffLog {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields {
            kind: Option<String>,
            message: String,
        }
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                match field.name() {
                    "kind" => self.kind = Some(format!("{value:?}")),
                    "message" => self.message = format!("{value:?}"),
                    _ => {}
                }
            }
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if fields
            .message
            .contains("Legacy delivered nothing through the stall")
            && let Some(kind) = fields.kind
        {
            self.0
                .lock()
                .unwrap()
                .push(kind.trim_matches('"').to_owned());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn relay_started_after_fence_blocks_hard_expiry_without_progress() {
    if !isolated(concat!(
        module_path!(),
        "::relay_started_after_fence_blocks_hard_expiry_without_progress"
    )) {
        return;
    }
    let logged = HandoffLog::default();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(logged.clone()))
        .unwrap();
    for step in [Step::AfterFence, Step::BeforeLock] {
        let stalled = Stalled::dead_tail();
        let clock = Clock::new();
        let tasks = stalled.start();
        clock.started().await;
        for minute in [20, 40, 60] {
            clock.to(minute * MINUTE - TICK).await;
            stalled.legacy.reconnects.fetch_add(1, Ordering::SeqCst);
            clock.to(minute * MINUTE).await;
            stalled.assert_waiting("only the soft clock follows the new epoch");
        }
        let legacy = Arc::clone(&stalled.legacy);
        let io = Arc::clone(&stalled.io);
        let reached = hook_reached(step, move || {
            assert!(!io.relaying.swap(true, Ordering::SeqCst));
            assert_eq!(legacy.reconnects.load(Ordering::SeqCst), 3);
            assert_eq!(candidate().sends(), (0, 0));
        });
        clock.to(HARD - Duration::from_nanos(1)).await;
        stalled.assert_waiting("the hard clock is one nanosecond short");
        assert!(!reached.load(Ordering::SeqCst));
        clock.to(HARD).await;
        assert!(reached.load(Ordering::SeqCst));
        assert!(fence_calls(&stalled.io) > 0);
        assert_eq!(stalled.legacy.reconnects.load(Ordering::SeqCst), 3);
        assert_eq!(candidate().sends(), (0, 0));
        stalled.assert_waiting("a late relay still blocks the exact hard boundary");
        clock.to(HARD + Duration::from_nanos(1)).await;
        stalled.assert_waiting("the rejected attempt published no init");
        stalled.io.relaying.store(false, Ordering::SeqCst);
        clock.to(HARD + TICK).await;
        assert_eq!(adoption(CHANNEL), Adoption::Committed);
        drop(clock);
        stalled.assert_adopted_at_end(Some(0)).await;
        finish(tasks).await;
    }
    assert_eq!(*logged.0.lock().unwrap(), ["hard", "hard"]);
}

#[tokio::test(start_paused = true)]
async fn renewed_owned_epoch_between_fence_and_admit_refuses_both_commit_paths() {
    if !isolated(concat!(
        module_path!(),
        "::renewed_owned_epoch_between_fence_and_admit_refuses_both_commit_paths"
    )) {
        return;
    }
    for expired in [false, true] {
        let stalled = Stalled::dead_tail();
        let clock = Clock::new();
        let tasks = stalled.start();
        clock.started().await;
        if !expired {
            *stalled.legacy.frontier.lock().unwrap() = Some(stalled.len());
            *stalled.io.custody.lock().unwrap() = Ok(Custody::Free);
        }
        let gate = Arc::clone(&stalled.harness.gate);
        let reached = hook_reached(Step::AfterFence, move || {
            gate.lost();
            gate.acquired();
        });
        let boundary = if expired { SOFT } else { 3 * TICK };
        clock.to(boundary).await;
        assert!(reached.load(Ordering::SeqCst));
        stalled.assert_waiting("a newly Owned epoch is different from the pre-fence epoch");
        clock.to(boundary + 15 * TICK).await;
        assert_eq!(adoption(CHANNEL), Adoption::Committed);
        drop(clock);
        finish(tasks).await;
    }
}

#[tokio::test(start_paused = true)]
async fn frontier_decrease_restarts_the_hard_clock_despite_epoch_churn() {
    if !isolated(concat!(
        module_path!(),
        "::frontier_decrease_restarts_the_hard_clock_despite_epoch_churn"
    )) {
        return;
    }
    let first = row("m0", "previously delivered");
    let body = [first.clone(), row("m1", "undelivered"), closed()].concat();
    let stalled = Stalled::new(
        &body,
        body.len() as u64,
        Some(first.len() as u64),
        Custody::Row,
    );
    let clock = Clock::new();
    let tasks = stalled.start();
    clock.started().await;
    assert_eq!(
        *stalled.legacy.frontier.lock().unwrap(),
        Some(first.len() as u64)
    );
    clock.to(30 * MINUTE).await;
    *stalled.legacy.frontier.lock().unwrap() = Some(0);
    // The following tick observes the decrease; both clocks restart at that tick.
    clock.to(30 * MINUTE + TICK).await;
    stalled.assert_waiting("frontier decrease is delivery progress");
    for minute in [40, 50, 60, 70] {
        clock.to(minute * MINUTE).await;
        stalled.legacy.reconnects.fetch_add(1, Ordering::SeqCst);
        clock.to(minute * MINUTE + TICK).await;
        stalled.assert_waiting("epoch churn prevents soft expiry only");
    }
    clock.to(HARD - Duration::from_nanos(1)).await;
    stalled.assert_waiting("the original hard deadline is one nanosecond short");
    clock.to(HARD).await;
    stalled.assert_waiting("frontier decrease restarted the original hard deadline");
    clock.to(HARD + Duration::from_nanos(1)).await;
    stalled.assert_waiting("the original hard deadline remains superseded");
    for minute in [80, 90, 100] {
        clock.to(minute * MINUTE + TICK).await;
        stalled.legacy.reconnects.fetch_add(1, Ordering::SeqCst);
        clock.to(minute * MINUTE + 2 * TICK).await;
        stalled.assert_waiting("epoch churn cannot restart the hard clock");
    }
    let restarted_hard = 110 * MINUTE + TICK;
    clock.to(restarted_hard - Duration::from_nanos(1)).await;
    stalled.assert_waiting("the restarted hard deadline is one nanosecond short");
    clock.to(restarted_hard).await;
    assert_eq!(
        adoption(CHANNEL),
        Adoption::Committed,
        "the exact hard deadline follows the observed frontier decrease"
    );
    assert_eq!(*stalled.legacy.frontier.lock().unwrap(), Some(0));
    assert_eq!(stalled.legacy.reconnects.load(Ordering::SeqCst), 7);
    assert_eq!(candidate().sends(), (0, 0));
    assert_eq!(fence_calls(&stalled.io), 1);
    clock.to(restarted_hard + Duration::from_nanos(1)).await;
    assert_eq!(adoption(CHANNEL), Adoption::Committed);
    assert_eq!(fence_calls(&stalled.io), 1, "the handoff commits once");
    drop(clock);
    stalled.assert_adopted_at_end(Some(0)).await;
    finish(tasks).await;
}

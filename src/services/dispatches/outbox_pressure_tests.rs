use super::*;
use std::io::Write;
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Lines {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl Lines {
    fn subscriber(&self) -> impl tracing::Subscriber + Send + Sync + 'static {
        crate::logging::test_capture::pin_callsite_interest();
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(self.clone())
            .finish()
    }

    fn events(&self) -> Vec<String> {
        String::from_utf8(self.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains("[dispatch-outbox]"))
            .map(str::to_owned)
            .collect()
    }
}

fn busy() -> PressureSnapshot {
    PressureSnapshot {
        pool_size: 15,
        pool_idle: 3,
        pool_max: 18,
        effective_reserve: 6,
    }
}

fn idle() -> PressureSnapshot {
    PressureSnapshot {
        pool_idle: 4,
        ..busy()
    }
}

fn field(line: &str, expected: &str) {
    assert!(
        line.split_whitespace().any(|part| part == expected),
        "missing {expected}: {line}"
    );
}

#[test]
fn pressure_warning_contains_exact_snapshot_used_by_gate() {
    let lines = Lines::default();
    let _subscriber = tracing::subscriber::set_default(lines.subscriber());
    let now = Instant::now();
    let mut pressure = OutboxPressure::new(now);
    assert!(!pressure.yield_tick(idle(), "test-owner", now));
    assert!(lines.events().is_empty());
    assert!(pressure.yield_tick(busy(), "test-owner", now));
    assert_eq!(pressure.poll_interval(), MAX_POLL);
    let events = lines.events();
    assert_eq!(events.len(), 1);
    field(&events[0], "WARN");
    assert!(events[0].contains("agentdesk::services::dispatches::outbox_queue:"));
    for expected in [
        "pool_size=15",
        "pool_idle=3",
        "pool_max=18",
        "effective_reserve=6",
        "in_flight=12",
        "background_budget=12",
        "last_completed_drain_elapsed_ms=null",
        "window_elapsed_ms=0",
        "skip_count=1",
        "drain_attempt_count=0",
        "claim_count=0",
    ] {
        field(&events[0], expected);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn pressure_window_reports_skips_and_drain_attempts_between_warnings() {
    let lines = Lines::default();
    let _subscriber = tracing::subscriber::set_default(lines.subscriber());
    let now = Instant::now();
    let mut pressure = OutboxPressure::new(now);
    assert!(pressure.yield_tick(busy(), "test-owner", now));
    assert!(pressure.yield_tick(busy(), "test-owner", now + Duration::from_secs(5)));
    assert!(!pressure.yield_tick(idle(), "test-owner", now + Duration::from_secs(10)));
    pressure
        .drain(std::future::ready(2), || now + Duration::from_secs(10))
        .await;
    assert_eq!(pressure.poll_interval(), FAST_POLL);
    pressure
        .drain(std::future::ready(0), || now + Duration::from_secs(20))
        .await;
    assert_eq!(pressure.poll_interval(), Duration::from_millis(750));
    assert!(pressure.yield_tick(busy(), "test-owner", now + Duration::from_secs(30)));
    let events = lines.events();
    // A 20s clear is shorter than the hold, so re-entry stays one episode.
    assert_eq!(events.len(), 3);
    field(&events[0], "WARN");
    field(&events[1], "DEBUG");
    field(&events[2], "DEBUG");
    for expected in [
        "skip_count=2",
        "drain_attempt_count=2",
        "claim_count=2",
        "window_elapsed_ms=30000",
        "last_completed_drain_elapsed_ms=10000",
    ] {
        field(&events[2], expected);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn pressure_window_uses_null_until_first_completed_drain() {
    let lines = Lines::default();
    let _subscriber = tracing::subscriber::set_default(lines.subscriber());
    let now = Instant::now();
    let mut pressure = OutboxPressure::new(now);
    assert!(pressure.yield_tick(busy(), "test-owner", now));
    field(&lines.events()[0], "last_completed_drain_elapsed_ms=null");
    pressure
        .drain(std::future::ready(1), || now + Duration::from_secs(10))
        .await;
    assert!(pressure.yield_tick(busy(), "test-owner", now + Duration::from_secs(29)));
    assert!(pressure.yield_tick(busy(), "test-owner", now + Duration::from_secs(30)));
    assert!(pressure.yield_tick(busy(), "test-owner", now + Duration::from_secs(59)));
    assert!(pressure.yield_tick(busy(), "test-owner", now + Duration::from_secs(60)));
    let events = lines.events();
    assert_eq!(events.len(), 5);
    field(&events[0], "WARN");
    for line in &events[1..] {
        field(line, "DEBUG");
    }
    for (line, expected) in [
        (&events[1], ["window_elapsed_ms=29000", "skip_count=1"]),
        (&events[2], ["window_elapsed_ms=30000", "skip_count=2"]),
        (&events[3], ["window_elapsed_ms=29000", "skip_count=1"]),
        (&events[4], ["window_elapsed_ms=30000", "skip_count=2"]),
    ] {
        for value in expected {
            field(line, value);
        }
    }
    field(&events[2], "last_completed_drain_elapsed_ms=20000");
    field(&events[4], "last_completed_drain_elapsed_ms=50000");
    field(&events[4], "drain_attempt_count=0");
    field(&events[4], "claim_count=0");
}

/// Production pressure once flapped every 5-15s and logged a
/// WARN + "cleared" INFO pair per flap (46 of each in 17 minutes).
#[test]
fn flapping_pressure_logs_one_warning_and_one_sustained_clear() {
    let lines = Lines::default();
    let _subscriber = tracing::subscriber::set_default(lines.subscriber());
    let start = Instant::now();
    let mut pressure = OutboxPressure::new(start);
    let mut t = 0;
    for gap in [5, 15, 5, 10, 15, 5, 5, 10, 15, 5] {
        assert!(pressure.yield_tick(busy(), "test-owner", start + Duration::from_secs(t)));
        t += gap;
        assert!(!pressure.yield_tick(idle(), "test-owner", start + Duration::from_secs(t)));
        t += gap;
    }
    assert!(!pressure.yield_tick(idle(), "test-owner", start + Duration::from_secs(t + 29)));
    assert!(!pressure.yield_tick(idle(), "test-owner", start + Duration::from_secs(t + 30)));
    let events = lines.events();
    let at = |level: &str| {
        events
            .iter()
            .filter(|l| l.split_whitespace().any(|p| p == level))
            .count()
    };
    assert_eq!((at("WARN"), at("INFO")), (1, 1), "{events:#?}");
    assert!(
        events
            .last()
            .unwrap()
            .contains("foreground pool pressure cleared")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn pressure_clear_reports_episode_totals() {
    use std::future::ready;

    let lines = Lines::default();
    let _subscriber = tracing::subscriber::set_default(lines.subscriber());
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let owner = "test-owner";
    let mut pressure = OutboxPressure::new(start);
    let transitions = || {
        lines
            .events()
            .into_iter()
            .filter(|line| {
                line.split_whitespace()
                    .any(|part| matches!(part, "WARN" | "INFO"))
            })
            .collect::<Vec<_>>()
    };

    assert!(!pressure.yield_tick(idle(), owner, at(0)));
    pressure.drain(ready(11), || at(0)).await;
    assert!(pressure.yield_tick(busy(), owner, at(1)));
    assert!(!pressure.yield_tick(idle(), owner, at(6)));
    pressure.drain(ready(2), || at(6)).await;
    assert!(!pressure.yield_tick(idle(), owner, at(7)));
    pressure.drain(ready(0), || at(7)).await;
    assert!(pressure.yield_tick(busy(), owner, at(8)));
    assert!(pressure.yield_tick(busy(), owner, at(31)));

    assert!(!pressure.yield_tick(idle(), owner, at(36)));
    pressure.drain(ready(3), || at(36)).await;
    assert!(pressure.yield_tick(busy(), owner, at(40)));
    assert!(pressure.yield_tick(busy(), owner, at(61)));

    assert!(!pressure.yield_tick(idle(), owner, at(66)));
    pressure.drain(ready(5), || at(66)).await;
    assert!(!pressure.yield_tick(idle(), owner, at(95)));
    assert_eq!(transitions().len(), 1);
    assert!(!pressure.yield_tick(idle(), owner, at(96)));

    pressure.drain(ready(13), || at(96)).await;
    assert!(pressure.yield_tick(busy(), owner, at(97)));
    assert!(!pressure.yield_tick(idle(), owner, at(102)));
    pressure.drain(ready(7), || at(102)).await;
    assert!(!pressure.yield_tick(idle(), owner, at(132)));

    let events = transitions();
    assert_eq!(events.len(), 4, "{events:#?}");
    for (pair, (skips, attempts, claims)) in events.chunks_exact(2).zip([(5, 4, 10), (1, 1, 7)]) {
        field(&pair[0], "WARN");
        assert!(pair[0].contains("yielding drain to foreground under pool pressure"));
        let clear = &pair[1];
        field(clear, "INFO");
        assert!(clear.contains("foreground pool pressure cleared"));
        field(clear, &format!("episode_skip_count={skips}"));
        field(clear, &format!("episode_drain_attempt_count={attempts}"));
        field(clear, &format!("episode_claim_count={claims}"));
    }
}

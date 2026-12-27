use std::time::{Duration, Instant};

const BUSY: Duration = Duration::from_millis(100);
const IDLE: Duration = Duration::from_secs(1);
const COLLECT_EVERY: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct Pace {
    collected_at: Option<Instant>,
}

impl Pace {
    pub(super) fn collect(&mut self, now: Instant) -> bool {
        let due = self
            .collected_at
            .is_none_or(|at| now.saturating_duration_since(at) >= COLLECT_EVERY);
        if due {
            self.collected_at = Some(now);
        }
        due
    }

    pub(super) fn wait(active: Option<usize>) -> Duration {
        match active {
            Some(0) => IDLE,
            _ => BUSY,
        }
    }
}

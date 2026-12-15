use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    static CURRENT: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Installs a deadline on this thread and restores the previous (outer) one on drop.
pub struct ScopedBridgeDeadline {
    previous: Option<Instant>,
}

#[cfg(any(test, feature = "test-support"))]
impl ScopedBridgeDeadline {
    pub fn install(deadline: Instant) -> Self {
        let previous = CURRENT.with(|cell| cell.replace(Some(deadline)));
        Self { previous }
    }
}

impl Drop for ScopedBridgeDeadline {
    fn drop(&mut self) {
        let previous = self.previous.take();
        CURRENT.with(|cell| cell.set(previous));
    }
}

/// The armed deadline, or `None` when no bounded eval is in flight and callers keep their defaults.
pub fn current() -> Option<Instant> {
    CURRENT.with(Cell::get)
}

/// The remaining budget: `Some(Duration::ZERO)` once the deadline has passed, `None` when unarmed.
pub fn remaining() -> Option<Duration> {
    current().map(|deadline| {
        deadline
            .checked_duration_since(Instant::now())
            .unwrap_or(Duration::ZERO)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_scope_restores_the_outer_deadline_then_clears() {
        let outer = Instant::now() + Duration::from_secs(60);
        let inner = Instant::now() + Duration::from_secs(5);
        {
            let _outer = ScopedBridgeDeadline::install(outer);
            {
                let _inner = ScopedBridgeDeadline::install(inner);
                assert_eq!(current(), Some(inner));
            }
            assert_eq!(current(), Some(outer));
        }
        assert_eq!(current(), None);
    }
}

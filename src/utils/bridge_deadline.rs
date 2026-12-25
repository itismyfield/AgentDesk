use std::cell::Cell;
use std::time::{Duration, Instant};

thread_local! {
    static CURRENT: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub struct ScopedBridgeDeadline {
    previous: Option<Instant>,
}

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

pub fn current() -> Option<Instant> {
    CURRENT.with(Cell::get)
}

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

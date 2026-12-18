use std::sync::atomic::{AtomicU32, Ordering};

use sqlx::PgPool;

/// #3651: process-global count of runtime-pool connections reserved for
/// foreground turn ingestion. Set once when the runtime pool is built
/// (`connect`) from `config.database.foreground_reserve`. `0` (the initial
/// value, and the value left in place for the boot-only startup warmup pool)
/// disables background backpressure entirely — `background_should_yield` then
/// always returns `false`, preserving pre-#3651 behaviour.
pub(super) static FOREGROUND_RESERVE: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug)]
pub struct PressureSnapshot {
    pub pool_size: u32,
    pub pool_idle: u32,
    pub pool_max: u32,
    pub effective_reserve: u32,
}

impl PressureSnapshot {
    pub fn in_flight(self) -> u32 {
        self.pool_size.saturating_sub(self.pool_idle)
    }

    pub fn background_budget(self) -> u32 {
        self.pool_max.saturating_sub(self.effective_reserve)
    }

    pub fn should_yield(self) -> bool {
        self.effective_reserve != 0 && self.in_flight() >= self.background_budget()
    }
}

pub fn pressure_snapshot(pool: &PgPool) -> PressureSnapshot {
    PressureSnapshot {
        effective_reserve: FOREGROUND_RESERVE.load(Ordering::Acquire),
        pool_size: pool.size(),
        pool_idle: pool.num_idle() as u32,
        pool_max: pool.options().get_max_connections(),
    }
}

// Existing boundary tests use the same snapshot predicate as the runtime gate.
#[cfg(test)]
pub(super) fn should_yield_for_counters(
    reserve: u32,
    size: u32,
    num_idle: u32,
    max_connections: u32,
) -> bool {
    PressureSnapshot {
        effective_reserve: reserve,
        pool_size: size,
        pool_idle: num_idle,
        pool_max: max_connections,
    }
    .should_yield()
}

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod memory;

#[derive(Clone, Debug)]
pub struct Boot {
    pub id: String,
    pub started_at_ms: i64,
    pub(crate) monotonic: std::time::Instant,
}

pub fn initialize() -> &'static Boot {
    static BOOT: OnceLock<Boot> = OnceLock::new();
    BOOT.get_or_init(|| Boot {
        monotonic: std::time::Instant::now(),
        id: uuid::Uuid::new_v4().to_string(),
        started_at_ms: chrono::Utc::now().timestamp_millis(),
    })
}

/// Schedule the memory samples of one server process: the boot sample ten minutes after boot,
/// then periodic samples at fifteen and sixty minutes and every hour after that.
pub fn schedule_memory_sample() {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        static SCHEDULED: std::sync::Once = std::sync::Once::new();
        SCHEDULED.call_once(|| {
            let boot = initialize();
            let started = tokio::time::Instant::from_std(boot.monotonic);
            tokio::spawn(async move {
                let mut at = 600;
                loop {
                    tokio::time::sleep_until(started + std::time::Duration::from_secs(at)).await;
                    let uptime_secs = started.elapsed().as_secs();
                    let kind = if at == 600 { "boot" } else { "periodic" };
                    tokio::task::spawn_blocking(move || {
                        memory::log_sample(boot, uptime_secs, kind)
                    });
                    at = match at {
                        600 => 900,
                        900 => 3600,
                        _ => at + 3600,
                    };
                }
            });
        });
    }
}

/// `Gauge` kinds, in the order the memory samples report them.
pub mod cache {
    pub const READ_STAMP: usize = 0;
    pub const REGISTRY: usize = 1;
    pub const NOTICE_BATCH: usize = 2;
    pub const NATIVE_SOURCES: usize = 3;
    pub const SNAPSHOT: usize = 4;
}

/// Entries and estimated bytes summed over the live gauges of each cache kind.
static TOTALS: [[AtomicUsize; 2]; 5] = [const { [const { AtomicUsize::new(0) }; 2] }; 5];

/// One cache's last reported entries and estimated bytes; dropping it withdraws them.
#[derive(Default)]
pub struct Gauge<const KIND: usize>([AtomicUsize; 2]);

impl<const KIND: usize> Gauge<KIND> {
    pub const fn new() -> Self {
        Self([const { AtomicUsize::new(0) }; 2])
    }

    pub fn set(&self, entries: usize, bytes: usize) {
        for (index, value) in [entries, bytes].into_iter().enumerate() {
            let old = self.0[index].swap(value, Ordering::Relaxed);
            TOTALS[KIND][index].fetch_add(value.wrapping_sub(old), Ordering::Relaxed);
        }
    }
}

impl<const KIND: usize> Drop for Gauge<KIND> {
    fn drop(&mut self) {
        self.set(0, 0);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Boot {
    pub fn for_test(id: String, started_at_ms: i64, monotonic: std::time::Instant) -> Self {
        Self {
            id,
            started_at_ms,
            monotonic,
        }
    }
}

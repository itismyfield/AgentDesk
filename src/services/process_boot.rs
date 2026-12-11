use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod memory;

/// Set `AGENTDESK_MALLOC_RELIEF=0` to disable macOS 10-minute `malloc_zone_pressure_relief` (enabled by default).
pub const MALLOC_RELIEF_ENV: &str = "AGENTDESK_MALLOC_RELIEF";
#[cfg(target_os = "macos")]
const MALLOC_RELIEF_INTERVAL_SECS: u64 = 600;

pub fn malloc_relief_enabled(value: Option<&str>) -> bool {
    value != Some("0")
}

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
            #[cfg(target_os = "macos")]
            let mut next_relief =
                malloc_relief_enabled(std::env::var(MALLOC_RELIEF_ENV).ok().as_deref())
                    .then_some(MALLOC_RELIEF_INTERVAL_SECS);
            tokio::spawn(async move {
                let mut next_sample = 600;
                loop {
                    #[cfg(target_os = "macos")]
                    let at = next_relief.map_or(next_sample, |relief| next_sample.min(relief));
                    #[cfg(not(target_os = "macos"))]
                    let at = next_sample;
                    tokio::time::sleep_until(started + std::time::Duration::from_secs(at)).await;
                    let sample = (next_sample == at).then(|| {
                        let uptime_secs = started.elapsed().as_secs();
                        let kind = if at == 600 { "boot" } else { "periodic" };
                        next_sample = match next_sample {
                            600 => 900,
                            900 => 3600,
                            _ => next_sample + 3600,
                        };
                        (uptime_secs, kind)
                    });
                    #[cfg(target_os = "macos")]
                    let run_relief = if next_relief == Some(at) {
                        next_relief = Some(at + MALLOC_RELIEF_INTERVAL_SECS);
                        true
                    } else {
                        false
                    };
                    tokio::task::spawn_blocking(move || {
                        if let Some((uptime_secs, kind)) = sample {
                            memory::log_sample(boot, uptime_secs, kind);
                        }
                        #[cfg(target_os = "macos")]
                        if run_relief {
                            memory::release_malloc_pressure();
                        }
                    });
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

#[cfg(test)]
mod tests {
    use super::malloc_relief_enabled;

    #[test]
    fn malloc_relief_switch_disables_only_for_zero() {
        assert!(!malloc_relief_enabled(Some("0")));
        assert!(malloc_relief_enabled(Some(" 0 ")));
        assert!(malloc_relief_enabled(None));
        assert!(malloc_relief_enabled(Some("")));
        assert!(malloc_relief_enabled(Some("1")));
        assert!(malloc_relief_enabled(Some("false")));
    }
}

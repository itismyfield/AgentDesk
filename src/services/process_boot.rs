use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod memory {
    use super::Boot;

    #[derive(Default)]
    struct Memory {
        rss_bytes: Option<u64>,
        pss_bytes: Option<u64>,
        phys_footprint_bytes: Option<u64>,
        peak_rss_bytes: Option<u64>,
    }

    pub(super) fn log_sample(boot: &Boot, uptime_secs: u64, kind: &str) {
        let memory = measure();
        let [read_stamp, registry, notice_batch, native_sources, snapshot] =
            super::TOTALS.each_ref().map(|[entries, bytes]| {
                [entries, bytes].map(|total| total.load(std::sync::atomic::Ordering::Relaxed))
            });
        tracing::info!(
            boot_id = %boot.id,
            uptime_secs,
            rss_bytes = memory.rss_bytes,
            pss_bytes = memory.pss_bytes,
            phys_footprint_bytes = memory.phys_footprint_bytes,
            boot_peak_rss_bytes = memory.peak_rss_bytes,
            read_stamp_entries = read_stamp[0],
            read_stamp_bytes = read_stamp[1],
            registry_entries = registry[0],
            registry_bytes = registry[1],
            notice_batch_entries = notice_batch[0],
            notice_batch_bytes = notice_batch[1],
            native_sources_entries = native_sources[0],
            native_sources_bytes = native_sources[1],
            snapshot_entries = snapshot[0],
            snapshot_bytes = snapshot[1],
            "process {kind} memory sample"
        );
    }

    #[cfg(target_os = "linux")]
    fn measure() -> Memory {
        let rollup = std::fs::read_to_string("/proc/self/smaps_rollup").ok();
        let status = std::fs::read_to_string("/proc/self/status").ok();
        Memory {
            rss_bytes: proc_bytes(rollup.as_deref(), "Rss:")
                .or_else(|| proc_bytes(status.as_deref(), "VmRSS:")),
            pss_bytes: proc_bytes(rollup.as_deref(), "Pss:"),
            peak_rss_bytes: proc_bytes(status.as_deref(), "VmHWM:"),
            ..Memory::default()
        }
    }

    #[cfg(target_os = "linux")]
    fn proc_bytes(text: Option<&str>, key: &str) -> Option<u64> {
        let value = text?.lines().find_map(|line| line.strip_prefix(key))?;
        let kib = value
            .trim_end()
            .strip_suffix("kB")?
            .trim()
            .parse::<u64>()
            .ok()?;
        kib.checked_mul(1024)
    }

    #[cfg(target_os = "macos")]
    fn measure() -> Memory {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
        // SAFETY: the V0 flavor writes the matching C struct for our own PID on success.
        let info = unsafe {
            let rc = libc::proc_pid_rusage(
                libc::getpid(),
                libc::RUSAGE_INFO_V0,
                info.as_mut_ptr().cast(),
            );
            (rc == 0).then(|| info.assume_init())
        };
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        // SAFETY: getrusage initializes the C struct on success. Darwin reports ru_maxrss in bytes.
        let peak_rss_bytes = unsafe {
            (libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) == 0)
                .then(|| u64::try_from(usage.assume_init().ru_maxrss).ok())
                .flatten()
        };
        Memory {
            rss_bytes: info.as_ref().map(|info| info.ri_resident_size),
            phys_footprint_bytes: info.map(|info| info.ri_phys_footprint),
            peak_rss_bytes,
            ..Memory::default()
        }
    }

    #[cfg(target_os = "macos")]
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: libc::size_t)
        -> libc::size_t;
    }

    #[cfg(target_os = "macos")]
    pub(super) fn release_malloc_pressure() {
        // SAFETY: null targets all malloc zones and goal 0 requests maximal relief.
        let released_bytes = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
        tracing::debug!(released_bytes, "malloc_zone_pressure_relief completed");
    }
}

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

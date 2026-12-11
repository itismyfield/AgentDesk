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
    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: libc::size_t) -> libc::size_t;
}

#[cfg(target_os = "macos")]
pub(super) fn release_malloc_pressure() {
    // SAFETY: null targets all malloc zones and goal 0 requests maximal relief.
    let released_bytes = unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
    tracing::debug!(released_bytes, "malloc_zone_pressure_relief completed");
}

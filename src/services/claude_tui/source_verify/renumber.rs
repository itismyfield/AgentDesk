use std::sync::OnceLock;

use chrono::{DateTime, Utc};

use crate::services::tui_o::shadow::capture::FileMatch;
use crate::services::tui_prompt_dedupe::binding_events::SourceId;

pub(crate) fn renumbered(
    pin: &SourceId,
    pinned_at: Option<DateTime<Utc>>,
    file: (u64, u64),
) -> bool {
    renumbered_file((pin.dev, pin.ino), pinned_at, file)
}

pub(crate) fn renumbered_file(
    recorded: (u64, u64),
    recorded_at: Option<DateTime<Utc>>,
    live: (u64, u64),
) -> bool {
    FileMatch::between(recorded, live) == FileMatch::Renumbered
        && recorded_at.is_some_and(before_boot)
}

pub(crate) fn before_boot(at: DateTime<Utc>) -> bool {
    boot_time().is_some_and(|boot| at < boot)
}

pub(crate) fn under_new_device(pin: &SourceId, (dev, _): (u64, u64)) -> SourceId {
    SourceId { dev, ..pin.clone() }
}

fn boot_time() -> Option<DateTime<Utc>> {
    #[cfg(test)]
    if let Some(boot) = TEST_BOOT.with(std::cell::Cell::get) {
        return boot;
    }
    static BOOT: OnceLock<DateTime<Utc>> = OnceLock::new();
    if let Some(boot) = BOOT.get() {
        return Some(*boot);
    }
    let boot = os_boot_time()?;
    Some(*BOOT.get_or_init(|| boot))
}

#[cfg(target_os = "macos")]
fn os_boot_time() -> Option<DateTime<Utc>> {
    let mut value = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut size = std::mem::size_of::<libc::timeval>();
    let name = c"kern.boottime";
    let read = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&mut value as *mut libc::timeval).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 || size != std::mem::size_of::<libc::timeval>() || value.tv_sec <= 0 {
        return None;
    }
    let micros = u32::try_from(value.tv_usec).ok()?;
    DateTime::from_timestamp(value.tv_sec, micros.saturating_mul(1_000))
}

#[cfg(target_os = "linux")]
fn os_boot_time() -> Option<DateTime<Utc>> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().find_map(|line| line.strip_prefix("btime "))?;
    let secs = line.trim().parse::<i64>().ok().filter(|secs| *secs > 0)?;
    DateTime::from_timestamp(secs, 0)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn os_boot_time() -> Option<DateTime<Utc>> {
    None
}

#[cfg(test)]
thread_local! {
    static TEST_BOOT: std::cell::Cell<Option<Option<DateTime<Utc>>>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn boot_time_for_tests(boot: Option<DateTime<Utc>>) -> TestBootGuard {
    TEST_BOOT.with(|cell| cell.set(Some(boot)));
    TestBootGuard
}

#[cfg(test)]
pub(crate) struct TestBootGuard;

#[cfg(test)]
impl Drop for TestBootGuard {
    fn drop(&mut self) {
        TEST_BOOT.with(|cell| cell.set(None));
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::*;
#[cfg(target_os = "linux")]
fn at(seconds: u64) -> SystemTime {
    std::time::UNIX_EPOCH + Duration::from_secs(seconds)
}

#[cfg(target_os = "linux")]
#[test]
fn linux_start_keeps_the_boot_fraction_and_follows_a_clock_step() {
    let boot = at(1_000) + Duration::from_millis(990);
    let uptime = Duration::from_secs(50);
    let started = boot + Duration::from_millis(2_500);
    for step in [Duration::ZERO, Duration::from_secs(60)] {
        assert_eq!(
            linux_start(boot + uptime + step, uptime, 250, 100),
            Some(started + step)
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn mac_reads_the_start_of_another_users_process() {
    // SAFETY: geteuid takes no arguments and always succeeds.
    assert_ne!(unsafe { libc::geteuid() }, 0, "run as a regular user");
    let own = std::process::id();
    assert_eq!(process_start(own).unwrap(), process_start(own).unwrap());
    let launchd = process_start(1).expect("another user's process start is readable");
    assert_ne!(launchd.identity, process_start(own).unwrap().identity);
}

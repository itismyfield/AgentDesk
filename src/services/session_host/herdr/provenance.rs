//! OS reads behind E7 and the pane probe: socket peer, a process's parent, start, environment
//! and exec path, and one consistent config read. Unsupported platforms read as Unverified.
#![cfg_attr(not(test), allow(dead_code))]

use std::fs::{File, Metadata};
use std::io::Read;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::observe::{ConfigRead, RestoreUnverified, ServerProvenance};

/// Larger than any canonical config; a bigger file is not read past this.
const CONFIG_READ_LIMIT: u64 = 4096;

/// A process start in the units its platform reports. Equality is the identity check, so
/// it never compares a converted clock; a zero reading is never an identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartIdentity {
    /// macOS `proc_bsdinfo` start: epoch seconds and microseconds.
    Darwin { seconds: u64, micros: u64 },
    /// Linux `/proc/<pid>/stat` start: clock ticks after boot.
    LinuxTicks(u64),
}

/// A process start: its identity, and the wall-clock time E7 compares other times with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessStart {
    pub identity: StartIdentity,
    pub wall_clock: SystemTime,
}

pub(crate) struct OsProvenance;

impl ServerProvenance for OsProvenance {
    fn process_start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        process_start(pid)
    }

    fn process_env(&self, pid: u32, key: &str) -> Result<Vec<String>, RestoreUnverified> {
        let entries = process_environ(pid)?;
        let prefix = format!("{key}=");
        Ok(entries
            .iter()
            .filter_map(|entry| entry.strip_prefix(prefix.as_str()))
            .map(str::to_string)
            .collect())
    }

    fn read_config(&self, path: &Path) -> Result<ConfigRead, RestoreUnverified> {
        read_config(path)
    }

    fn config_publication(&self, path: &Path) -> Result<Option<SystemTime>, RestoreUnverified> {
        #[cfg(unix)]
        return super::managed_config::publication::read(path);
        #[cfg(not(unix))]
        {
            let _ = path;
            Err(RestoreUnverified::PlatformUnsupported)
        }
    }
}

fn read_config(path: &Path) -> Result<ConfigRead, RestoreUnverified> {
    read_config_between(path, || {})
}

/// Bytes and mtime come from one open file whose metadata is the same before and after
/// the read and still matches the path; `between` runs right after the bytes are read.
fn read_config_between(
    path: &Path,
    between: impl FnOnce(),
) -> Result<ConfigRead, RestoreUnverified> {
    let unreadable = |_| RestoreUnverified::ConfigUnreadable;
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(RestoreUnverified::ConfigMissing);
        }
        Err(_) => return Err(RestoreUnverified::ConfigUnreadable),
    };
    let before = file.metadata().map_err(unreadable)?;
    if !before.is_file() {
        return Err(RestoreUnverified::ConfigUnreadable);
    }
    if before.len() > CONFIG_READ_LIMIT {
        return Err(RestoreUnverified::ConfigNotCanonical);
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(CONFIG_READ_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(unreadable)?;
    between();
    let after = file.metadata().map_err(unreadable)?;
    let at_path = std::fs::metadata(path).map_err(unreadable)?;
    if !same_file_state(&before, &after) || !same_file_state(&before, &at_path) {
        return Err(RestoreUnverified::ConfigChanged);
    }
    let modified = before.modified().map_err(unreadable)?;
    Ok(ConfigRead { bytes, modified })
}

fn same_file_state(a: &Metadata, b: &Metadata) -> bool {
    #[cfg(unix)]
    let same_inode = {
        use std::os::unix::fs::MetadataExt;
        (a.dev(), a.ino(), a.ctime(), a.ctime_nsec())
            == (b.dev(), b.ino(), b.ctime(), b.ctime_nsec())
    };
    #[cfg(not(unix))]
    let same_inode = true;
    same_inode && a.len() == b.len() && a.modified().ok() == b.modified().ok()
}

/// macOS reports a process start as epoch seconds and microseconds.
fn macos_start(seconds: u64, micros: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_micros(micros)
}

/// Linux reports a process start in clock ticks after boot; `/proc/stat` btime is boot
/// in whole epoch seconds, so the result can be up to a second early, never late.
fn linux_start(ticks: u64, ticks_per_second: u64, boot_seconds: u64) -> Option<SystemTime> {
    if ticks_per_second == 0 {
        return None;
    }
    let after_boot = Duration::from_secs(ticks / ticks_per_second)
        + Duration::from_nanos((ticks % ticks_per_second) * 1_000_000_000 / ticks_per_second);
    Some(UNIX_EPOCH + Duration::from_secs(boot_seconds) + after_boot)
}

/// The environment strings in a macOS `KERN_PROCARGS2` buffer: argc, the exec path and
/// its padding, argc arguments, then environment entries up to the first empty one.
fn procargs2_environ(raw: &[u8]) -> Option<Vec<String>> {
    let argc = usize::try_from(i32::from_ne_bytes(raw.get(..4)?.try_into().ok()?)).ok()?;
    let rest = &raw[4..];
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let args_start = path_end + rest[path_end..].iter().position(|byte| *byte != 0)?;
    let mut strings = rest[args_start..].split(|byte| *byte == 0).skip(argc);
    let mut environ = Vec::new();
    for entry in strings.by_ref() {
        if entry.is_empty() {
            break;
        }
        environ.push(String::from_utf8_lossy(entry).into_owned());
    }
    Some(environ)
}

/// The argc arguments in a macOS `KERN_PROCARGS2` buffer, after the exec path and its padding.
fn procargs2_argv(raw: &[u8]) -> Option<Vec<String>> {
    let argc = usize::try_from(i32::from_ne_bytes(raw.get(..4)?.try_into().ok()?)).ok()?;
    let rest = &raw[4..];
    let path_end = rest.iter().position(|byte| *byte == 0)?;
    let args_start = path_end + rest[path_end..].iter().position(|byte| *byte != 0)?;
    let argv: Vec<String> = rest[args_start..]
        .split(|byte| *byte == 0)
        .take(argc)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    (argv.len() == argc).then_some(argv)
}

/// The exec path a macOS `KERN_PROCARGS2` buffer starts with, after argc.
fn procargs2_exec_path(raw: &[u8]) -> Option<String> {
    let rest = raw.get(4..)?;
    let path = &rest[..rest.iter().position(|byte| *byte == 0)?];
    (!path.is_empty()).then(|| String::from_utf8_lossy(path).into_owned())
}

/// The parent pid in a Linux `/proc/<pid>/stat` line: the field after the state.
fn linux_stat_parent(stat: &str) -> Option<u32> {
    let (_, rest) = stat.rsplit_once(") ")?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// `/proc/<pid>/environ` entries. Linux reads it empty for a zombie, a kernel thread or a
/// process still inside exec, so empty is unreadable, never an environment without the key.
fn linux_environ(raw: &[u8]) -> Result<Vec<String>, RestoreUnverified> {
    let entries: Vec<String> = raw
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect();
    if entries.is_empty() {
        return Err(RestoreUnverified::ProcessUnreadable);
    }
    Ok(entries)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn bsd_info(pid: u32) -> Result<libc::proc_bsdinfo, RestoreUnverified> {
    use std::mem::MaybeUninit;
    let mut info: MaybeUninit<libc::proc_bsdinfo> = MaybeUninit::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`; the return is checked.
    let written = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written < size {
        return Err(RestoreUnverified::ProcessUnreadable);
    }
    // SAFETY: proc_pidinfo filled the whole struct.
    Ok(unsafe { info.assume_init() })
}

#[cfg(target_os = "macos")]
pub fn process_start(pid: u32) -> Result<ProcessStart, RestoreUnverified> {
    let info = bsd_info(pid)?;
    let (seconds, micros) = (info.pbi_start_tvsec, info.pbi_start_tvusec);
    if seconds == 0 {
        return Err(RestoreUnverified::ProcessUnreadable);
    }
    Ok(ProcessStart {
        identity: StartIdentity::Darwin { seconds, micros },
        wall_clock: macos_start(seconds, micros),
    })
}

/// When this host booted (`kern.boottime`), in the start identity's own units; `None` when unread.
#[cfg(target_os = "macos")]
pub fn boot_time() -> Option<StartIdentity> {
    let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    let mut boot = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut size = std::mem::size_of::<libc::timeval>();
    // SAFETY: sysctl writes at most `size` bytes into `boot`; the result and size are checked.
    let status = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut boot).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    let whole = status == 0 && size == std::mem::size_of::<libc::timeval>();
    let seconds = u64::try_from(boot.tv_sec)
        .ok()
        .filter(|s| whole && *s > 0)?;
    let micros = u64::try_from(boot.tv_usec).ok()?;
    Some(StartIdentity::Darwin { seconds, micros })
}

#[cfg(not(target_os = "macos"))]
pub fn boot_time() -> Option<StartIdentity> {
    None
}

/// The kernel's parent pid, the field `sysctl KERN_PROC_PID` reports as `e_ppid`.
#[cfg(target_os = "macos")]
pub(crate) fn process_parent(pid: u32) -> Result<u32, RestoreUnverified> {
    Ok(bsd_info(pid)?.pbi_ppid)
}

#[cfg(unix)]
#[cfg(any(test, feature = "test-support"))]
pub fn process_start_for_test(pid: u32) -> Result<ProcessStart, RestoreUnverified> {
    process_start(pid)
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub(crate) fn process_start(pid: u32) -> Result<ProcessStart, RestoreUnverified> {
    let unreadable = RestoreUnverified::ProcessUnreadable;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| unreadable)?;
    let ticks = stat
        .rsplit_once(") ")
        .and_then(|(_, rest)| rest.split_whitespace().nth(19))
        .and_then(|field| field.parse::<u64>().ok())
        .filter(|ticks| *ticks > 0)
        .ok_or(unreadable)?;
    let boot = std::fs::read_to_string("/proc/stat").map_err(|_| unreadable)?;
    let boot_seconds = boot
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .ok_or(unreadable)?;
    // SAFETY: sysconf only reads a configuration value.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = u64::try_from(hz).map_err(|_| unreadable)?;
    Ok(ProcessStart {
        identity: StartIdentity::LinuxTicks(ticks),
        wall_clock: linux_start(ticks, hz, boot_seconds).ok_or(unreadable)?,
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn process_parent(pid: u32) -> Result<u32, RestoreUnverified> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|_| RestoreUnverified::ProcessUnreadable)?;
    linux_stat_parent(&stat).ok_or(RestoreUnverified::ProcessUnreadable)
}

// Herdr 0.9.5 can omit tty from pane.process_info even for a live terminal.
#[cfg(target_os = "linux")]
pub(crate) fn shell_tty(pid: u32) -> Option<std::path::PathBuf> {
    let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).ok()?;
    if !children.trim().is_empty() {
        return None;
    }
    let path = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
    path.starts_with("/dev/pts").then_some(path)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn shell_tty(pid: u32) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let tdev = u64::from(bsd_info(pid).ok()?.e_tdev);
    let mut child: libc::pid_t = 0;
    // SAFETY: the buffer is one pid wide and libproc is given its size in bytes.
    let bytes = unsafe {
        libc::proc_listchildpids(
            pid.try_into().ok()?,
            (&raw mut child).cast(),
            size_of_val(&child) as _,
        )
    };
    if bytes != 0 {
        return None;
    }
    std::fs::read_dir("/dev")
        .ok()?
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("ttys"))
        .find(|entry| entry.metadata().is_ok_and(|meta| meta.rdev() == tdev))
        .map(|entry| entry.path())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn shell_tty(_pid: u32) -> Option<std::path::PathBuf> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_start(_pid: u32) -> Result<ProcessStart, RestoreUnverified> {
    Err(RestoreUnverified::PlatformUnsupported)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_parent(_pid: u32) -> Result<u32, RestoreUnverified> {
    Err(RestoreUnverified::PlatformUnsupported)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn procargs2(pid: u32) -> Result<Vec<u8>, RestoreUnverified> {
    let unreadable = RestoreUnverified::ProcessUnreadable;
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    let mut size: libc::size_t = 0;
    // SAFETY: a size query; a null buffer asks the kernel only for the length.
    let probed = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if probed != 0 || size == 0 {
        return Err(unreadable);
    }
    let mut buffer = vec![0u8; size];
    // SAFETY: the kernel writes at most `size` bytes into `buffer` and updates `size`.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return Err(unreadable);
    }
    buffer.truncate(size);
    Ok(buffer)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_environ(pid: u32) -> Result<Vec<String>, RestoreUnverified> {
    procargs2_environ(&procargs2(pid)?).ok_or(RestoreUnverified::ProcessUnreadable)
}

#[cfg(target_os = "macos")]
pub(crate) fn process_argv(pid: u32) -> Result<Vec<String>, RestoreUnverified> {
    procargs2_argv(&procargs2(pid)?).ok_or(RestoreUnverified::ProcessUnreadable)
}

#[cfg(target_os = "macos")]
pub fn process_exec_path(pid: u32) -> Option<String> {
    procargs2_exec_path(&procargs2(pid).ok()?)
}

#[cfg(target_os = "linux")]
pub(crate) fn process_environ(pid: u32) -> Result<Vec<String>, RestoreUnverified> {
    let raw = std::fs::read(format!("/proc/{pid}/environ"))
        .map_err(|_| RestoreUnverified::ProcessUnreadable)?;
    linux_environ(&raw)
}

#[cfg(target_os = "linux")]
pub(crate) fn process_argv(pid: u32) -> Result<Vec<String>, RestoreUnverified> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline"))
        .map_err(|_| RestoreUnverified::ProcessUnreadable)?;
    linux_environ(&raw)
}

#[cfg(unix)]
#[cfg(any(test, feature = "test-support"))]
pub fn process_exec_path_for_test(pid: u32) -> Option<String> {
    process_exec_path(pid)
}

#[cfg(target_os = "linux")]
pub(crate) fn process_exec_path(pid: u32) -> Option<String> {
    let path = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    Some(path.to_string_lossy().into_owned())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_environ(_pid: u32) -> Result<Vec<String>, RestoreUnverified> {
    Err(RestoreUnverified::PlatformUnsupported)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_argv(_pid: u32) -> Result<Vec<String>, RestoreUnverified> {
    Err(RestoreUnverified::PlatformUnsupported)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_exec_path(_pid: u32) -> Option<String> {
    None
}

/// The pid of the process that accepted this connection, as the kernel recorded it.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(crate) fn socket_peer_pid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: LOCAL_PEERPID writes one pid_t into `pid`; the length is checked.
    let read = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&raw mut pid).cast(),
            &mut len,
        )
    };
    (read == 0 && pid > 0).then_some(pid as u32)
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
pub(crate) fn socket_peer_pid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: SO_PEERCRED writes one ucred into `cred`; the length is checked.
    let read = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &mut len,
        )
    };
    (read == 0 && cred.pid > 0).then_some(cred.pid as u32)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
pub(crate) fn socket_peer_pid(_stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    None
}

/// The audit token of the process behind a connection as the kernel reads it now: its pid and
/// exec generation, which changes on every exec of that pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerToken {
    pub pid: u32,
    pub version: u32,
    pub raw: [u32; 8],
}

#[cfg(target_os = "macos")]
pub(crate) fn socket_peer_token(stream: &std::os::unix::net::UnixStream) -> Option<PeerToken> {
    use std::os::fd::AsRawFd;
    let mut raw = [0u32; 8];
    let mut len = std::mem::size_of_val(&raw) as libc::socklen_t;
    // SAFETY: LOCAL_PEERTOKEN writes one 32-byte audit_token_t into `raw`; the length is checked.
    let read = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            raw.as_mut_ptr().cast(),
            &mut len,
        )
    };
    // audit_token_t keeps the pid in val[5] and the pid version in val[7].
    (read == 0 && len as usize == std::mem::size_of_val(&raw) && raw[5] > 0).then_some(PeerToken {
        pid: raw[5],
        version: raw[7],
        raw,
    })
}

/// The pid and start of the process that accepted this connection.
#[cfg(unix)]
pub fn socket_peer(
    stream: &std::os::unix::net::UnixStream,
) -> Result<(u32, ProcessStart), RestoreUnverified> {
    let pid = socket_peer_pid(stream).ok_or(RestoreUnverified::NoPeer)?;
    Ok((pid, process_start(pid)?))
}

#[cfg(test)]
#[path = "provenance_tests.rs"]
mod tests;

use std::time::Duration;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreUnverified {
    NoPeer,
    PlatformUnsupported,
    ProcessUnreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartIdentity {
    Darwin {
        seconds: u64,
        micros: u64,
    },
    LinuxTicks(u64),
    #[cfg(windows)]
    WindowsFileTime(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessStart {
    pub identity: StartIdentity,
    pub wall_clock: SystemTime,
}

pub(crate) fn start_text(start: StartIdentity) -> String {
    match start {
        StartIdentity::Darwin { seconds, micros } => format!("darwin:{seconds}.{micros:06}"),
        StartIdentity::LinuxTicks(ticks) => format!("linux-ticks:{ticks}"),
        #[cfg(windows)]
        StartIdentity::WindowsFileTime(ticks) => format!("windows-filetime:{ticks}"),
    }
}

#[cfg(target_os = "macos")]
fn macos_start(seconds: u64, micros: u64) -> SystemTime {
    std::time::UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_micros(micros)
}

#[cfg(target_os = "linux")]
fn linux_start(now: SystemTime, uptime: Duration, ticks: u64, hz: u32) -> Option<SystemTime> {
    let after_boot = Duration::from_secs(ticks).checked_div(hz)?;
    now.checked_sub(uptime)?.checked_add(after_boot)
}

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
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

#[cfg(target_os = "macos")]
fn procargs2_exec_path(raw: &[u8]) -> Option<String> {
    let rest = raw.get(4..)?;
    let path = &rest[..rest.iter().position(|byte| *byte == 0)?];
    (!path.is_empty()).then(|| String::from_utf8_lossy(path).into_owned())
}

#[cfg(target_os = "linux")]
fn linux_stat_parent(stat: &str) -> Option<u32> {
    let (_, rest) = stat.rsplit_once(") ")?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "linux")]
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
#[allow(unsafe_code)]
pub fn process_start(pid: u32) -> Result<ProcessStart, RestoreUnverified> {
    let unreadable = RestoreUnverified::ProcessUnreadable;
    let info = sysctl_bytes(&mut [
        libc::CTL_KERN,
        libc::KERN_PROC,
        libc::KERN_PROC_PID,
        pid as libc::c_int,
    ])?;
    if info.len() < std::mem::size_of::<libc::timeval>() {
        return Err(unreadable);
    }
    // SAFETY: `info` holds at least one timeval. It is a kinfo_proc, whose first member is the
    // extern_proc of the SDK's sys/proc.h, and that begins with the union holding p_starttime.
    let started = unsafe { info.as_ptr().cast::<libc::timeval>().read_unaligned() };
    let seconds = u64::try_from(started.tv_sec).map_err(|_| unreadable)?;
    let micros = u64::try_from(started.tv_usec).map_err(|_| unreadable)?;
    if seconds == 0 {
        return Err(unreadable);
    }
    Ok(ProcessStart {
        identity: StartIdentity::Darwin { seconds, micros },
        wall_clock: macos_start(seconds, micros),
    })
}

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
    let now = SystemTime::now();
    // SAFETY: zero is valid for both integer fields of timespec.
    let mut uptime: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: uptime is writable for one timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut uptime) } != 0 {
        return Err(unreadable);
    }
    let uptime = Duration::new(uptime.tv_sec as u64, uptime.tv_nsec as u32);
    // SAFETY: sysconf only reads a configuration value.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = u32::try_from(hz).map_err(|_| unreadable)?;
    Ok(ProcessStart {
        identity: StartIdentity::LinuxTicks(ticks),
        wall_clock: linux_start(now, uptime, ticks, hz).ok_or(unreadable)?,
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn process_parent(pid: u32) -> Result<u32, RestoreUnverified> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|_| RestoreUnverified::ProcessUnreadable)?;
    linux_stat_parent(&stat).ok_or(RestoreUnverified::ProcessUnreadable)
}

#[cfg(windows)]
pub(crate) fn running_process(
    pid: u32,
) -> Result<Option<std::os::windows::io::OwnedHandle>, RestoreUnverified> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    if pid == 0 {
        return Err(RestoreUnverified::ProcessUnreadable);
    }
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: the call takes no pointers and requests a non-inheritable handle.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(code) if code as u32 == ERROR_INVALID_PARAMETER => Ok(None),
            _ => Err(RestoreUnverified::ProcessUnreadable),
        };
    }
    // SAFETY: OpenProcess returned a new handle that nothing else owns.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: the owned handle stays open for this zero-length wait.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => Ok(Some(process)),
        WAIT_OBJECT_0 => Ok(None),
        _ => Err(RestoreUnverified::ProcessUnreadable),
    }
}

#[cfg(windows)]
pub(crate) fn process_start(pid: u32) -> Result<ProcessStart, RestoreUnverified> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetProcessTimes;
    const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;
    let unreadable = RestoreUnverified::ProcessUnreadable;
    let process = running_process(pid)?.ok_or(unreadable)?;
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the handle is open and every output points to a writable FILETIME.
    let read = unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let ticks = u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime);
    let since = ticks.checked_sub(UNIX_EPOCH_TICKS).filter(|_| read != 0);
    let since = Duration::from_micros(since.ok_or(unreadable)? / 10);
    Ok(ProcessStart {
        identity: StartIdentity::WindowsFileTime(ticks),
        wall_clock: SystemTime::UNIX_EPOCH + since,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) fn process_start(_pid: u32) -> Result<ProcessStart, RestoreUnverified> {
    Err(RestoreUnverified::PlatformUnsupported)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn process_parent(_pid: u32) -> Result<u32, RestoreUnverified> {
    Err(RestoreUnverified::PlatformUnsupported)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn sysctl_bytes(mib: &mut [libc::c_int]) -> Result<Vec<u8>, RestoreUnverified> {
    let unreadable = RestoreUnverified::ProcessUnreadable;
    let mut size: libc::size_t = 0;
    // SAFETY: a size query; a null buffer asks the kernel only for the length.
    let probed = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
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
            mib.len() as libc::c_uint,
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
fn procargs2(pid: u32) -> Result<Vec<u8>, RestoreUnverified> {
    sysctl_bytes(&mut [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int])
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
    (read == 0 && len as usize == std::mem::size_of_val(&raw) && raw[5] > 0).then_some(PeerToken {
        pid: raw[5],
        version: raw[7],
        raw,
    })
}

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

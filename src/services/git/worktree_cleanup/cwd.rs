use std::io;
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn has_live_cwd(candidate: &Path) -> io::Result<bool> {
    for pid in process_ids()? {
        let cwd = match read_cwd(pid) {
            Ok(Some(cwd)) => cwd,
            Ok(None) => continue,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(error) if error.raw_os_error() == Some(libc::ESRCH) => continue,
            Err(error) => {
                let st = std::fs::read_to_string(format!("/proc/{pid}/stat"));
                let cm = std::fs::read_to_string(format!("/proc/{pid}/comm"));
                eprintln!("CWD_DIAG pid={pid} err={error:?} raw={:?} comm={cm:?} stat={st:?}", error.raw_os_error());
                return Err(error);
            }
        };
        if !cwd.is_absolute() {
            eprintln!("CWD_DIAG_NONABS pid={pid} cwd={cwd:?}");
            return Err(io::Error::other("process cwd is unavailable"));
        }
        if cwd.starts_with(candidate) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(target_os = "linux")]
fn process_ids() -> io::Result<Vec<u32>> {
    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc")? {
        if let Ok(pid) = entry?.file_name().to_string_lossy().parse() {
            pids.push(pid);
        }
    }
    pids.contains(&std::process::id())
        .then_some(pids)
        .ok_or_else(|| io::Error::other("process inventory is incomplete"))
}

#[cfg(target_os = "linux")]
fn read_cwd(pid: u32) -> io::Result<Option<PathBuf>> {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let mut retry = true;
    loop {
        let error = match std::fs::read_link(proc.join("cwd")) {
            Ok(cwd) => return Ok(Some(cwd)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => error,
            Err(error) => return Err(error),
        };
        let stat = match std::fs::read(proc.join("stat")) {
            Ok(stat) => stat,
            Err(stat_error)
                if stat_error.kind() == io::ErrorKind::NotFound
                    || stat_error.raw_os_error() == Some(libc::ESRCH) =>
            {
                return Ok(None);
            }
            Err(_) => return Err(error),
        };
        if stat_proves_no_cwd(&stat) {
            return Ok(None);
        }
        if !retry {
            return Err(error);
        }
        retry = false;
    }
}

#[cfg(any(target_os = "linux", test))]
fn stat_proves_no_cwd(stat: &[u8]) -> bool {
    const PF_EXITING: u32 = 0x0000_0004;
    const PF_KTHREAD: u32 = 0x0020_0000;
    let stat = String::from_utf8_lossy(stat);
    let Some((_, fields)) = stat.rsplit_once(") ") else {
        return false;
    };
    let mut fields = fields.split_ascii_whitespace();
    let dead = matches!(fields.next(), Some("Z" | "X"));
    let flags = fields.nth(5).and_then(|flags| flags.parse::<u32>().ok());
    // An exiting leader can still have live siblings.
    let last_thread = fields.nth(10) == Some("1");
    flags.is_some_and(|flags| {
        flags & PF_KTHREAD != 0 || last_thread && (dead || flags & PF_EXITING != 0)
    })
}

#[cfg(target_os = "macos")]
fn process_ids() -> io::Result<Vec<u32>> {
    // SAFETY: a null buffer queries the count. The second call receives the full writable slice.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut pids = vec![0u32; count as usize + 64];
    let bytes = i32::try_from(std::mem::size_of_val(pids.as_slice())).map_err(io::Error::other)?;
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
    if count <= 0 || count as usize >= pids.len() {
        return Err(io::Error::other("process inventory is incomplete"));
    }
    pids.truncate(count as usize);
    pids.retain(|pid| *pid != 0);
    pids.contains(&std::process::id())
        .then_some(pids)
        .ok_or_else(|| io::Error::other("process inventory is incomplete"))
}

#[cfg(target_os = "macos")]
fn read_cwd(pid: u32) -> io::Result<Option<PathBuf>> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
    // SAFETY: the writable buffer matches PROC_PIDVNODEPATHINFO and holds size bytes.
    let count = unsafe {
        libc::proc_pidinfo(
            pid as i32,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if count <= 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(error)
        };
    }
    if count != size {
        return Err(io::Error::other("process cwd response is incomplete"));
    }
    // SAFETY: the exact-size response initialized the structure.
    let info = unsafe { info.assume_init() };
    let name = info.pvi_cdir.vip_path.as_flattened();
    // SAFETY: the byte slice aliases the initialized path array for its exact length.
    let name = unsafe { std::slice::from_raw_parts(name.as_ptr().cast(), name.len()) };
    let cwd = CStr::from_bytes_until_nul(name).map_err(io::Error::other)?;
    Ok(Some(OsStr::from_bytes(cwd.to_bytes()).into()))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn has_live_cwd(_candidate: &Path) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::stat_proves_no_cwd;

    fn stat(state: &str, flags: u32, threads: u32) -> String {
        format!("99 (worker ) task) {state} 1 99 99 0 -1 {flags} 0 0 0 0 0 0 0 0 20 0 {threads}")
    }

    #[test]
    fn linux_missing_cwd_recognizes_last_thread_before_zombie_state() {
        for state in ["R", "S", "D"] {
            assert!(
                stat_proves_no_cwd(stat(state, 4, 1).as_bytes()),
                "{state} with PF_EXITING and one thread has finished with its cwd"
            );
        }
    }

    #[test]
    fn linux_missing_cwd_preserves_on_unobserved_thread_count() {
        for state in ["R", "Z", "X"] {
            assert!(!stat_proves_no_cwd(stat(state, 4, 0).as_bytes()));
        }
    }

    #[test]
    fn linux_missing_cwd_preserves_if_siblings_may_be_alive() {
        for state in ["R", "S", "D", "Z", "X"] {
            assert!(!stat_proves_no_cwd(stat(state, 4, 2).as_bytes()));
        }
        assert!(stat_proves_no_cwd(stat("Z", 4, 1).as_bytes()));
    }

    #[test]
    fn linux_missing_cwd_requires_exit_or_kernel_thread_evidence() {
        assert!(!stat_proves_no_cwd(stat("R", 0, 1).as_bytes()));
        assert!(!stat_proves_no_cwd(b"99 (truncated) R 1"));
        assert!(stat_proves_no_cwd(stat("Z", 0, 1).as_bytes()));
        assert!(stat_proves_no_cwd(stat("I", 0x0020_0000, 1).as_bytes()));
    }
}

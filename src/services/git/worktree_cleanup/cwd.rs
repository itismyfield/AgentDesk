use std::io;
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn has_live_cwd(candidate: &Path) -> io::Result<bool> {
    // SAFETY: geteuid only reads the calling process's effective credentials.
    let uid = unsafe { libc::geteuid() };
    for pid in process_ids()? {
        if read_uid(pid)?.is_none_or(|owner| owner != uid) {
            continue;
        }
        match read_cwd(pid)? {
            Some(cwd) if cwd.starts_with(candidate) => return Ok(true),
            Some(cwd) if !cwd.is_absolute() => {
                return Err(io::Error::other("process cwd is unavailable"));
            }
            _ => {}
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
fn read_uid(pid: u32) -> io::Result<Option<u32>> {
    let status = match std::fs::read(format!("/proc/{pid}/status")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        status => status?,
    };
    String::from_utf8_lossy(&status)
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|uids| uids.split_ascii_whitespace().nth(1)?.parse().ok())
        .map(Some)
        .ok_or_else(|| io::Error::other("process effective UID is unavailable"))
}

#[cfg(target_os = "linux")]
fn read_cwd(pid: u32) -> io::Result<Option<PathBuf>> {
    const PF_KTHREAD: u32 = 0x0020_0000;
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let error = match std::fs::read_link(proc.join("cwd")) {
        Ok(cwd) => return Ok(Some(cwd)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => error,
        Err(error) => return Err(error),
    };
    let stat = match std::fs::read(proc.join("stat")) {
        Ok(stat) => stat,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let stat = String::from_utf8_lossy(&stat);
    let Some((_, fields)) = stat.rsplit_once(") ") else {
        return Err(error);
    };
    let mut fields = fields.split_ascii_whitespace();
    let dead = matches!(fields.next(), Some("Z" | "X"));
    let flags = fields.nth(5).and_then(|flags| flags.parse::<u32>().ok());
    match dead || flags.is_some_and(|flags| flags & PF_KTHREAD != 0) {
        true => Ok(None),
        false => Err(error),
    }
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
unsafe fn proc_info<T>(pid: u32, flavor: i32) -> io::Result<Option<T>> {
    let mut info = std::mem::MaybeUninit::<T>::uninit();
    let size = std::mem::size_of::<T>() as i32;
    // SAFETY: the caller matches T to the flavor. The buffer is writable for size bytes.
    let count =
        unsafe { libc::proc_pidinfo(pid as i32, flavor, 0, info.as_mut_ptr().cast(), size) };
    if count != size {
        let error = io::Error::last_os_error();
        return match (count, error.raw_os_error()) {
            (0, Some(libc::ESRCH)) => Ok(None),
            _ => Err(error),
        };
    }
    // SAFETY: the exact-size response initialized the structure for this flavor.
    Ok(Some(unsafe { info.assume_init() }))
}

#[cfg(target_os = "macos")]
fn read_uid(pid: u32) -> io::Result<Option<u32>> {
    // SAFETY: PROC_PIDT_SHORTBSDINFO writes proc_bsdshortinfo and reports the effective UID.
    let info = unsafe { proc_info::<libc::proc_bsdshortinfo>(pid, libc::PROC_PIDT_SHORTBSDINFO) }?;
    Ok(info
        .filter(|info| info.pbsi_status != libc::SZOMB)
        .map(|info| info.pbsi_uid))
}

#[cfg(target_os = "macos")]
fn read_cwd(pid: u32) -> io::Result<Option<PathBuf>> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    // SAFETY: PROC_PIDVNODEPATHINFO writes proc_vnodepathinfo.
    let info = unsafe { proc_info::<libc::proc_vnodepathinfo>(pid, libc::PROC_PIDVNODEPATHINFO) }?;
    let Some(info) = info else { return Ok(None) };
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

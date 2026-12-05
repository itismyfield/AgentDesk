use std::io;
use std::path::Path;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::PathBuf;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn has_live_cwd(candidate: &Path) -> io::Result<bool> {
    Ok(process_ids()?.into_iter().any(|pid| {
        read_cwd(pid).is_some_and(|cwd| cwd.is_absolute() && cwd.starts_with(candidate))
    }))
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
fn read_cwd(pid: u32) -> Option<PathBuf> {
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    (!cwd.as_os_str().as_encoded_bytes().ends_with(b" (deleted)")).then_some(cwd)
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
fn read_cwd(pid: u32) -> Option<PathBuf> {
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
    if count != size {
        return None;
    }
    // SAFETY: the exact-size response initialized the structure.
    let info = unsafe { info.assume_init() };
    let name = info.pvi_cdir.vip_path.as_flattened();
    // SAFETY: the byte slice aliases the initialized path array for its exact length.
    let name = unsafe { std::slice::from_raw_parts(name.as_ptr().cast(), name.len()) };
    let cwd = CStr::from_bytes_until_nul(name).ok()?;
    Some(OsStr::from_bytes(cwd.to_bytes()).into())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn has_live_cwd(_candidate: &Path) -> io::Result<bool> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(unix)]
use super::child_group::{ProcessGroupProbe, unix_process_presence};

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ProcessIdentity {
    starttime: Option<u128>,
    macos_lstart_hash: Option<u128>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessIdentityProbe {
    Same,
    GoneOrReused,
    ProbeError,
}

impl ProcessIdentity {
    pub fn capture(pid: u32) -> Self {
        Self {
            starttime: read_process_starttime(pid),
            macos_lstart_hash: read_lstart_hash_macos(pid),
        }
    }

    fn compare(&self, pid: u32) -> Option<bool> {
        let same = |saved: Option<u128>, read: fn(u32) -> Option<u128>| {
            saved.and_then(|saved| read(pid).map(|current| current == saved))
        };
        same(self.starttime, read_process_starttime)
            .or_else(|| same(self.macos_lstart_hash, read_lstart_hash_macos))
    }

    pub fn matches(&self, pid: u32) -> bool {
        !self.has_baseline() || self.compare(pid) == Some(true)
    }

    pub fn probe(&self, pid: u32) -> ProcessIdentityProbe {
        #[cfg(unix)]
        match unix_process_presence(pid) {
            ProcessGroupProbe::Gone => return ProcessIdentityProbe::GoneOrReused,
            ProcessGroupProbe::ProbeError => return ProcessIdentityProbe::ProbeError,
            ProcessGroupProbe::Live => {}
        }
        match self.compare(pid) {
            Some(true) => ProcessIdentityProbe::Same,
            Some(false) => ProcessIdentityProbe::GoneOrReused,
            None => ProcessIdentityProbe::ProbeError,
        }
    }

    #[cfg(any(test, unix))]
    pub(crate) fn from_persisted(starttime: Option<u128>, lstart_hash: Option<u128>) -> Self {
        Self {
            starttime,
            macos_lstart_hash: lstart_hash.filter(|_| cfg!(target_os = "macos")),
        }
    }

    pub(crate) fn persisted_starttime(&self) -> Option<u128> {
        self.starttime
    }

    pub(crate) fn persisted_macos_lstart_hash(&self) -> Option<u128> {
        self.macos_lstart_hash
    }

    pub(super) fn has_baseline(&self) -> bool {
        self.starttime.is_some() || self.macos_lstart_hash.is_some()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn raw_starttime(&self) -> Option<u128> {
        self.starttime.or(self.macos_lstart_hash)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn from_raw_for_test(starttime: Option<u128>) -> Self {
        Self {
            starttime,
            macos_lstart_hash: None,
        }
    }
}

pub(super) fn read_process_starttime(pid: u32) -> Option<u128> {
    #[cfg(target_os = "linux")]
    {
        return get_process_starttime(pid as i32).map(|v| v as u128);
    }
    #[cfg(target_os = "macos")]
    {
        return bsdinfo_macos(pid).map(|info| {
            u128::from(info.pbi_start_tvsec) * 1_000_000 + u128::from(info.pbi_start_tvusec)
        });
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(target_os = "macos")]
fn bsdinfo_macos(pid: u32) -> Option<libc::proc_bsdinfo> {
    use std::mem::MaybeUninit;
    let mut info: MaybeUninit<libc::proc_bsdinfo> = MaybeUninit::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes up to `size` bytes into `info` when it
    // returns a positive value. We check the return code before reading.
    let ret = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr() as *mut libc::c_void,
            size,
        )
    };
    if ret <= 0 || ret < size {
        return None;
    }
    // SAFETY: proc_pidinfo wrote a full struct.
    Some(unsafe { info.assume_init() })
}

#[cfg(not(target_os = "macos"))]
fn read_lstart_hash_macos(_pid: u32) -> Option<u128> {
    None
}

#[cfg(target_os = "macos")]
fn read_lstart_hash_macos(pid: u32) -> Option<u128> {
    use std::hash::{Hash, Hasher};

    let output = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let lstart = String::from_utf8_lossy(&output.stdout);
    let lstart = lstart.trim();
    if lstart.is_empty() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    lstart.hash(&mut hasher);
    Some(hasher.finish() as u128)
}

#[cfg(all(unix, target_os = "linux"))]
pub(super) fn pid_is_zombie(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            parse_linux_proc_stat_after_comm(&stat)
                .and_then(|rest| rest.split_whitespace().next())
                .map(str::to_string)
        })
        .is_some_and(|state| state == "Z")
}

#[cfg(all(unix, target_os = "macos"))]
pub(super) fn pid_is_zombie(pid: u32) -> bool {
    bsdinfo_macos(pid).is_some_and(|info| info.pbi_status == libc::SZOMB)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(super) fn pid_is_zombie(_pid: u32) -> bool {
    false
}

#[cfg(all(unix, target_os = "linux"))]
pub(super) fn parse_linux_proc_stat_after_comm(stat: &str) -> Option<&str> {
    stat.rsplit_once(") ").map(|(_, rest)| rest)
}

#[cfg(all(unix, target_os = "linux"))]
pub(super) fn parse_linux_proc_stat_starttime(stat: &str) -> Option<u64> {
    let after_comm = parse_linux_proc_stat_after_comm(stat)?;
    after_comm
        .split_whitespace()
        .nth(19)
        .and_then(|field| field.parse().ok())
}

#[cfg(target_os = "linux")]
fn get_process_starttime(pid: i32) -> Option<u64> {
    let stat_path = format!("/proc/{}/stat", pid);
    let content = std::fs::read_to_string(stat_path).ok()?;
    parse_linux_proc_stat_starttime(&content)
}

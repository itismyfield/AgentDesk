#[cfg(unix)]
use std::io;
use std::time::Duration;

pub const EXIT_DRAIN: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessGroupProbe {
    Live,
    Gone,
    ProbeError,
}

#[cfg(unix)]
fn unix_kill_zero_probe(target: libc::pid_t) -> ProcessGroupProbe {
    // SAFETY: signal 0 performs only a kernel existence/permission check without delivering a signal.
    if unsafe { libc::kill(target, 0) } == 0 {
        return ProcessGroupProbe::Live;
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => ProcessGroupProbe::Gone,
        Some(libc::EPERM) => ProcessGroupProbe::Live,
        _ => ProcessGroupProbe::ProbeError,
    }
}

#[cfg(windows)]
fn windows_process_presence(pid: u32) -> ProcessGroupProbe {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0, WAIT_TIMEOUT,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: the call takes no pointers and requests a non-inheritable handle.
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(code) if code as u32 == ERROR_INVALID_PARAMETER => ProcessGroupProbe::Gone,
            Some(code) if code as u32 == ERROR_ACCESS_DENIED => ProcessGroupProbe::Live,
            _ => ProcessGroupProbe::ProbeError,
        };
    }
    // SAFETY: OpenProcess returned a new handle that nothing else owns.
    let process = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: the owned handle stays open for this zero-length wait.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } {
        WAIT_TIMEOUT => ProcessGroupProbe::Live,
        WAIT_OBJECT_0 => ProcessGroupProbe::Gone,
        _ => ProcessGroupProbe::ProbeError,
    }
}

pub fn process_presence(pid: u32) -> ProcessGroupProbe {
    let Ok(valid_pid) = i32::try_from(pid) else {
        return ProcessGroupProbe::ProbeError;
    };
    if valid_pid <= 0 {
        return ProcessGroupProbe::ProbeError;
    }
    #[cfg(unix)]
    {
        unix_kill_zero_probe(valid_pid as libc::pid_t)
    }
    #[cfg(windows)]
    {
        windows_process_presence(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = valid_pid;
        ProcessGroupProbe::ProbeError
    }
}

#[cfg(unix)]
pub fn process_group_probe(pgid: u32) -> ProcessGroupProbe {
    let Ok(valid_pgid) = i32::try_from(pgid) else {
        return ProcessGroupProbe::ProbeError;
    };
    if valid_pgid <= 0 {
        return ProcessGroupProbe::ProbeError;
    }
    unix_kill_zero_probe(-(valid_pgid as libc::pid_t))
}

#[cfg(unix)]
pub(crate) struct UnreapedChild {
    pid: u32,
    pub(super) owned_group: bool,
}

#[cfg(unix)]
impl UnreapedChild {
    pub(crate) fn new(pid: u32, spawned_in_own_group: bool) -> Self {
        Self {
            pid,
            owned_group: pid > 1
                && unsafe {
                    libc::getpgrp() != pid as i32
                        && (spawned_in_own_group || libc::getpgid(pid as i32) == pid as i32)
                },
        }
    }

    pub(crate) fn exited(&self) -> io::Result<bool> {
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            } == 0
            {
                return Ok(unsafe { info.si_pid() } != 0);
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    pub(crate) fn signal_group(&self, force: bool) -> io::Result<bool> {
        if !self.owned_group {
            return Ok(false);
        }
        if !self.exited()? && unsafe { libc::getpgid(self.pid as i32) } != self.pid as i32 {
            return Ok(false);
        }
        self.send_group_signal(force)
    }

    pub(crate) fn has_orphans(&self) -> io::Result<bool> {
        use ProcessGroupProbe::{Gone, Live, ProbeError};
        if !self.owned_group {
            return Ok(false);
        }
        let pid = self.pid;
        match (process_group_probe(pid), process_presence(pid)) {
            (Live, Gone) => Ok(true),
            (Gone, _) | (_, Live) => Ok(false),
            (ProbeError, _) | (_, ProbeError) => Err(io::Error::other("relay group probe failed")),
        }
    }

    pub(crate) fn signal_orphans(&self, force: bool) -> io::Result<bool> {
        if !self.has_orphans()? {
            return Ok(false);
        }
        self.send_group_signal(force)
    }

    fn send_group_signal(&self, force: bool) -> io::Result<bool> {
        let signal = if force { libc::SIGKILL } else { libc::SIGTERM };
        if unsafe { libc::kill(-(self.pid as i32), signal) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(false)
        } else {
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::wait::{WAIT_CAP, poll_within};
    use std::cell::RefCell;

    #[tokio::test]
    async fn process_presence_reports_live_gone_and_invalid_pid_probe_error() {
        assert_eq!(process_presence(0), ProcessGroupProbe::ProbeError);
        assert_eq!(process_presence(u32::MAX), ProcessGroupProbe::ProbeError);
        assert_eq!(
            process_presence(std::process::id()),
            ProcessGroupProbe::Live
        );
        #[cfg(unix)]
        {
            // SAFETY: signal 0 performs only a kernel existence/permission check on PID 1.
            let rc = unsafe { libc::kill(1, 0) };
            if rc != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) {
                assert_eq!(process_presence(1), ProcessGroupProbe::Live);
            }
        }

        let child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/C", "exit 0"])
                .spawn()
                .unwrap()
        } else {
            std::process::Command::new("true").spawn().unwrap()
        };
        let dead_pid = child.id();
        let child = RefCell::new(child);
        poll_within(
            async || match child.borrow_mut().try_wait() {
                Ok(Some(_)) => Ok(()),
                Ok(None) => Err("child has not exited yet".into()),
                Err(error) => Err(format!("try_wait failed: {error}")),
            },
            WAIT_CAP,
            "reap short-lived child process",
        )
        .await
        .unwrap();
        assert_eq!(process_presence(dead_pid), ProcessGroupProbe::Gone);
    }
}

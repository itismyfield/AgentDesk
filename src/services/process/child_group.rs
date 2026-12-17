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
    if unsafe { libc::kill(target, 0) } == 0 {
        return ProcessGroupProbe::Live;
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => ProcessGroupProbe::Gone,
        Some(libc::EPERM) => ProcessGroupProbe::Live,
        _ => ProcessGroupProbe::ProbeError,
    }
}

#[cfg(unix)]
pub(crate) fn unix_process_presence(pid: u32) -> ProcessGroupProbe {
    unix_kill_zero_probe(pid as libc::pid_t)
}

#[cfg(unix)]
pub fn process_group_probe(pgid: u32) -> ProcessGroupProbe {
    unix_kill_zero_probe(-(pgid as libc::pid_t))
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
        match (process_group_probe(pid), unix_process_presence(pid)) {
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

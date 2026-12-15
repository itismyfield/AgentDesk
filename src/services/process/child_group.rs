#[cfg(unix)]
use std::io;
use std::time::Duration;

pub const EXIT_DRAIN: Duration = Duration::from_secs(1);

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
        use super::ProcessGroupProbe::{Gone, Live, ProbeError};
        if !self.owned_group {
            return Ok(false);
        }
        match (
            super::process_group_probe(self.pid),
            super::unix_process_presence(self.pid),
        ) {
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

//! Unix-only `replay_policy` live tests that reach Discord runtime items; the file stays beside
//! the module it tests.

use std::process::{Child, Command};

#[path = "../replay_policy/live/observer_tests.rs"]
mod replay_policy_live_observer;

struct FixtureWrapper(Child);

impl FixtureWrapper {
    fn spawn(command: &mut Command) -> Self {
        crate::services::process::configure_child_process_group(command);
        Self(command.spawn().unwrap())
    }

    fn is_alive(&self) -> bool {
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // Keep the exited leader's PID reserved while the descendants finish writing.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                self.0.id() as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        assert_eq!(
            rc,
            0,
            "observe wrapper exit: {}",
            std::io::Error::last_os_error()
        );
        unsafe { info.si_pid() == 0 }
    }
}

impl Drop for FixtureWrapper {
    fn drop(&mut self) {
        unsafe { libc::kill(-(self.0.id() as libc::pid_t), libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

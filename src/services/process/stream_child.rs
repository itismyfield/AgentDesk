pub mod stream_queue;

use std::io;
use std::process::{Child, ExitStatus};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

pub use super::child_group::EXIT_DRAIN;
#[cfg(unix)]
use super::child_group::UnreapedChild;
use crate::services::provider::{CancelToken, CancelWatchdog, cancel_requested};

pub const EXIT_POLL: Duration = Duration::from_millis(100);
pub struct StreamChild {
    pid: u32,
    #[cfg(unix)]
    group: UnreapedChild,
    status: Option<ExitStatus>,
    exited_at: Option<Instant>,
    token: Option<Arc<CancelToken>>,
    watchdog: Option<CancelWatchdog>,
}

impl StreamChild {
    pub fn new(
        child: &Child,
        token: Option<Arc<CancelToken>>,
        watchdog: Option<CancelWatchdog>,
    ) -> Self {
        let pid = child.id();
        #[cfg(all(any(test, feature = "test-support"), unix))]
        stream_queue::test_delay::register_pid(pid);
        Self {
            pid,
            #[cfg(unix)]
            // The unreaped group leader reserves this PID until cleanup completes.
            group: UnreapedChild::new(pid, false),
            status: None,
            exited_at: None,
            token,
            watchdog,
        }
    }

    fn detach(&mut self) {
        drop(self.watchdog.take());
        if let Some(token) = &self.token {
            token.clear_child_pid_if_matches(self.pid);
        }
    }

    fn observe_exit(&mut self, child: &mut Child) -> io::Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            if !self.group.exited()? {
                return Ok(());
            }
            self.detach();
            if self.group.owned_group {
                let _ = self.group.signal_group(false);
                std::thread::sleep(Duration::from_millis(200));
                let _ = self.group.signal_group(true);
            }
            self.status = Some(child.wait()?);
        }
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn WaitForSingleObject(handle: *mut std::ffi::c_void, milliseconds: u32) -> u32;
            }
            match unsafe { WaitForSingleObject(child.as_raw_handle(), 0) } {
                0 => {
                    self.detach();
                    self.status = Some(child.wait()?);
                }
                258 => return Ok(()),
                _ => return Err(io::Error::last_os_error()),
            }
        }
        if self.status.is_some() {
            self.exited_at = Some(Instant::now());
            #[cfg(all(any(test, feature = "test-support"), unix))]
            stream_queue::test_delay::after_exit();
        }
        Ok(())
    }

    pub fn observe_and_seal<T>(
        &mut self,
        child: &mut Child,
        output: &stream_queue::Receiver<T>,
    ) -> io::Result<()> {
        self.observe_exit(child)?;
        if self.exited_at.is_some_and(|at| at.elapsed() >= EXIT_DRAIN) {
            output.seal();
        }
        Ok(())
    }

    pub fn try_wait(&mut self, child: &mut Child) -> io::Result<Option<ExitStatus>> {
        self.observe_exit(child)?;
        Ok(self.status)
    }

    pub fn stop_group(&mut self, child: &mut Child) -> io::Result<ExitStatus> {
        self.observe_exit(child)?;
        #[cfg(unix)]
        if self.status.is_none() && self.group.owned_group {
            let _ = self.group.signal_group(false);
            std::thread::sleep(Duration::from_millis(200));
            let _ = self.group.signal_group(true);
            self.detach();
            self.status = Some(child.wait()?);
            self.exited_at = Some(Instant::now());
        }
        self.terminate(child);
        self.status
            .ok_or_else(|| io::Error::other("child exit status unavailable"))
    }

    pub fn terminate(&mut self, child: &mut Child) {
        if self.observe_exit(child).is_err() {
            return;
        }
        if self.status.is_none() {
            self.detach();
            super::kill_child_tree(child);
            self.status = child.wait().ok();
            self.exited_at = Some(Instant::now());
        }
    }

    pub fn wait(&mut self, child: &mut Child) -> io::Result<ExitStatus> {
        self.wait_with_cancel(child, |lifecycle, child| {
            lifecycle.terminate(child);
            Ok(())
        })
    }

    pub(crate) fn wait_with_cancel(
        &mut self,
        child: &mut Child,
        mut cancel: impl FnMut(&mut Self, &mut Child) -> io::Result<()>,
    ) -> io::Result<ExitStatus> {
        loop {
            self.observe_exit(child)?;
            if let Some(status) = self.status {
                return Ok(status);
            }
            if cancel_requested(self.token.as_deref()) {
                cancel(self, child)?;
            }
            std::thread::sleep(EXIT_POLL);
        }
    }
}

pub fn spawn_reader<T: Send + 'static>(
    read: impl FnOnce() -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read());
    });
    rx
}

// Called only after child exit/termination; escaped descendants cannot hold up finalization.
pub fn finish_reader<T: Default>(rx: &mpsc::Receiver<T>) -> T {
    rx.recv_timeout(EXIT_DRAIN).unwrap_or_default()
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod test_fixture;

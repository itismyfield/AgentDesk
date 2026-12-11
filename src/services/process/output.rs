use std::{
    io::{self, Read},
    process::{Child, ExitStatus, Output},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use super::stream_child::{EXIT_DRAIN, EXIT_POLL, StreamChild, spawn_reader};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CapturedStream {
    pub bytes: Vec<u8>,
    pub total: u64,
}

impl CapturedStream {
    pub fn dropped(&self) -> u64 {
        self.total - self.bytes.len() as u64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupStop {
    Exited,
    TimedOut,
    Cancelled,
}

#[derive(Debug)]
pub struct GroupOutput {
    pub status: ExitStatus,
    pub stop: GroupStop,
    pub stdout: CapturedStream,
    pub stderr: CapturedStream,
    pub capture_incomplete: bool,
}

/// Runs a process-group leader to exit, timeout or cancel, stopping its whole group while the
/// unreaped leader still reserves the PGID; pipes held by escaped descendants stop the capture
/// one drain window after exit and mark it incomplete.
pub fn capture_group_output(
    mut child: Child,
    timeout: Duration,
    limit: usize,
    cancelled: impl Fn() -> bool,
) -> io::Result<GroupOutput> {
    let stdout = BoundedReader::spawn(child.stdout.take(), limit);
    let stderr = BoundedReader::spawn(child.stderr.take(), limit);
    let mut lifecycle = StreamChild::new(&child, None, None);
    let deadline = Instant::now() + timeout;
    let (status, stop) = loop {
        if let Some(status) = lifecycle.try_wait(&mut child)? {
            break (status, GroupStop::Exited);
        }
        let stop = if Instant::now() >= deadline {
            GroupStop::TimedOut
        } else if cancelled() {
            GroupStop::Cancelled
        } else {
            std::thread::sleep(EXIT_POLL);
            continue;
        };
        break (lifecycle.stop_group(&mut child)?, stop);
    };
    let drain_deadline = Instant::now() + EXIT_DRAIN;
    let (stdout, stdout_complete) = stdout.finish(drain_deadline);
    let (stderr, stderr_complete) = stderr.finish(drain_deadline);
    Ok(GroupOutput {
        status,
        stop,
        stdout,
        stderr,
        capture_incomplete: !(stdout_complete && stderr_complete),
    })
}

struct BoundedReader {
    captured: Arc<Mutex<CapturedStream>>,
    done: mpsc::Receiver<bool>,
}

impl BoundedReader {
    fn spawn(pipe: Option<impl Read + Send + 'static>, limit: usize) -> Self {
        let captured = Arc::new(Mutex::new(CapturedStream::default()));
        let sink = captured.clone();
        let done = spawn_reader(move || {
            let Some(mut pipe) = pipe else {
                return true;
            };
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => return true,
                    Ok(read) => {
                        let mut captured = sink.lock().unwrap();
                        let keep = read.min(limit.saturating_sub(captured.bytes.len()));
                        captured.bytes.extend_from_slice(&chunk[..keep]);
                        captured.total += read as u64;
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => return false,
                }
            }
        });
        Self { captured, done }
    }

    fn finish(self, deadline: Instant) -> (CapturedStream, bool) {
        let complete = self
            .done
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or(false);
        let captured = std::mem::take(&mut *self.captured.lock().unwrap());
        (captured, complete)
    }
}

/// Wait for process output and kill the child process group on timeout.
pub fn wait_with_output_timeout(
    child: Child,
    timeout: Duration,
    label: &str,
) -> Result<Output, String> {
    wait_for_output(child, timeout, label, Child::wait_with_output)
        .map_err(|error| error.to_string())
}

fn wait_for_output(
    child: Child,
    timeout: Duration,
    label: &str,
    read_output: impl FnOnce(Child) -> io::Result<Output> + Send + 'static,
) -> io::Result<Output> {
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = tx.send(read_output(child));
    });
    match rx.recv_timeout(timeout) {
        Ok(result) => {
            let _ = waiter.join();
            result.map_err(|error| io::Error::other(format!("Failed to read output: {error}")))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            super::kill_pid_tree(pid);
            if rx.recv_timeout(Duration::from_secs(2)).is_ok() {
                let _ = waiter.join();
            }
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{label} timed out after {}s", timeout.as_secs()),
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other(format!(
            "{label} output waiter disconnected"
        ))),
    }
}

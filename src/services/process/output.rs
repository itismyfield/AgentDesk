use std::{
    io::{self, Read},
    process::{Child, Command, ExitStatus, Output},
    sync::mpsc,
    time::{Duration, Instant},
};

use super::stream_child::{EXIT_DRAIN, EXIT_POLL, StreamChild};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CapturedStream {
    pub bytes: Vec<u8>,
    pub total: u64,
}

impl CapturedStream {
    pub fn dropped(&self) -> u64 {
        self.total - self.bytes.len() as u64
    }

    fn append(&mut self, chunk: &[u8], limit: usize) {
        let keep = chunk.len().min(limit.saturating_sub(self.bytes.len()));
        self.bytes.extend_from_slice(&chunk[..keep]);
        self.total += chunk.len() as u64;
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

pub fn capture_group_output(
    mut child: Child,
    timeout: Duration,
    limit: usize,
    cancelled: impl Fn() -> bool,
) -> io::Result<GroupOutput> {
    let mut capture = Capture::new(&mut child, limit);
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
            capture.pump(EXIT_POLL);
            continue;
        };
        break (lifecycle.stop_group(&mut child)?, stop);
    };
    let (stdout, stderr, complete) = capture.finish(Instant::now() + EXIT_DRAIN);
    Ok(GroupOutput {
        status,
        stop,
        stdout,
        stderr,
        capture_incomplete: !complete,
    })
}

#[cfg(unix)]
struct Stream {
    pipe: Option<std::fs::File>,
    captured: CapturedStream,
    failed: bool,
}

#[cfg(unix)]
impl Stream {
    fn new(pipe: Option<impl Into<std::os::fd::OwnedFd>>) -> Self {
        Self {
            pipe: pipe.map(|pipe| std::fs::File::from(pipe.into())),
            captured: CapturedStream::default(),
            failed: false,
        }
    }

    fn read_ready(&mut self, limit: usize) {
        let Some(pipe) = &mut self.pipe else {
            return;
        };
        let mut chunk = [0u8; 8192];
        match pipe.read(&mut chunk) {
            Ok(0) => self.pipe = None,
            Ok(read) => self.captured.append(&chunk[..read], limit),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(_) => self.abandon(),
        }
    }

    fn abandon(&mut self) {
        self.failed |= self.pipe.take().is_some();
    }
}

#[cfg(unix)]
struct Capture {
    streams: [Stream; 2],
    limit: usize,
}

#[cfg(unix)]
impl Capture {
    fn new(child: &mut Child, limit: usize) -> Self {
        Self {
            streams: [
                Stream::new(child.stdout.take()),
                Stream::new(child.stderr.take()),
            ],
            limit,
        }
    }

    fn pump(&mut self, wait: Duration) {
        use std::os::fd::AsRawFd;
        let mut fds: Vec<libc::pollfd> = self
            .streams
            .iter()
            .filter_map(|stream| stream.pipe.as_ref())
            .map(|pipe| libc::pollfd {
                fd: pipe.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        if fds.is_empty() {
            std::thread::sleep(wait);
            return;
        }
        let millis = i32::try_from(wait.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: `fds` holds `fds.len()` initialized pollfd entries for open descriptors.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
        if rc < 0 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                self.streams.iter_mut().for_each(Stream::abandon);
            }
            return;
        }
        let mut ready = fds.iter().map(|fd| fd.revents != 0);
        for stream in self.streams.iter_mut().filter(|s| s.pipe.is_some()) {
            if ready.next() == Some(true) {
                stream.read_ready(self.limit);
            }
        }
    }

    fn finish(mut self, deadline: Instant) -> (CapturedStream, CapturedStream, bool) {
        while self.streams.iter().any(|stream| stream.pipe.is_some()) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            self.pump(left);
        }
        self.streams.iter_mut().for_each(Stream::abandon);
        let complete = self.streams.iter().all(|stream| !stream.failed);
        let [stdout, stderr] = self.streams;
        (stdout.captured, stderr.captured, complete)
    }
}

#[cfg(not(unix))]
struct Capture {
    stdout: BoundedReader,
    stderr: BoundedReader,
}

#[cfg(not(unix))]
impl Capture {
    fn new(child: &mut Child, limit: usize) -> Self {
        Self {
            stdout: BoundedReader::spawn(child.stdout.take(), limit),
            stderr: BoundedReader::spawn(child.stderr.take(), limit),
        }
    }

    fn pump(&mut self, wait: Duration) {
        std::thread::sleep(wait);
    }

    fn finish(self, deadline: Instant) -> (CapturedStream, CapturedStream, bool) {
        let (stdout, stdout_complete) = self.stdout.finish(deadline);
        let (stderr, stderr_complete) = self.stderr.finish(deadline);
        (stdout, stderr, stdout_complete && stderr_complete)
    }
}

#[cfg(not(unix))]
struct BoundedReader {
    captured: std::sync::Arc<std::sync::Mutex<CapturedStream>>,
    done: mpsc::Receiver<bool>,
}

#[cfg(not(unix))]
impl BoundedReader {
    fn spawn(pipe: Option<impl Read + Send + 'static>, limit: usize) -> Self {
        let captured = std::sync::Arc::new(std::sync::Mutex::new(CapturedStream::default()));
        let sink = captured.clone();
        let done = super::stream_child::spawn_reader(move || {
            let Some(mut pipe) = pipe else {
                return true;
            };
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => return true,
                    Ok(read) => sink.lock().unwrap().append(&chunk[..read], limit),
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

pub fn wait_with_output_timeout(
    child: Child,
    timeout: Duration,
    label: &str,
) -> Result<Output, String> {
    output_within(child, timeout, label).map_err(|error| error.to_string())
}

/// Runs `command` in its own process group and kills the group on timeout, which is reported as
/// [`io::ErrorKind::TimedOut`].
pub fn status_within(mut command: Command, timeout: Duration) -> io::Result<ExitStatus> {
    super::configure_child_process_group(&mut command);
    let mut child = command.spawn()?;
    let deadline = Instant::now() + timeout;
    loop {
        let error = match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
            Ok(None) => io::ErrorKind::TimedOut.into(),
            Err(error) => error,
        };
        super::kill_child_tree(&mut child);
        return Err(error);
    }
}

/// Kills the child's process tree on timeout and reports it as [`io::ErrorKind::TimedOut`].
pub fn output_within(child: Child, timeout: Duration, label: &str) -> io::Result<Output> {
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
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

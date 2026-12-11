use std::{
    io::{self, Read},
    process::{Child, ExitStatus, Output},
    sync::mpsc,
    time::Duration,
};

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

pub fn capture_group_output(
    child: Child,
    timeout: Duration,
    limit: usize,
    _cancelled: impl Fn() -> bool,
) -> io::Result<GroupOutput> {
    let captured = |bytes: Vec<u8>| CapturedStream {
        total: bytes.len() as u64,
        bytes,
    };
    match wait_for_output(child, timeout, "command", move |mut child| {
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let reader = std::thread::spawn(move || drain(stdout, limit));
        let stderr = drain(stderr, limit);
        let status = child.wait()?;
        let stdout = reader
            .join()
            .map_err(|_| io::Error::other("stdout reader panicked"))??;
        Ok(Output {
            status,
            stdout,
            stderr: stderr?,
        })
    }) {
        Ok(output) => Ok(GroupOutput {
            status: output.status,
            stop: GroupStop::Exited,
            stdout: captured(output.stdout),
            stderr: captured(output.stderr),
            capture_incomplete: false,
        }),
        Err(error) if error.kind() == io::ErrorKind::TimedOut => Ok(GroupOutput {
            status: std::os::unix::process::ExitStatusExt::from_raw(0),
            stop: GroupStop::TimedOut,
            stdout: CapturedStream::default(),
            stderr: CapturedStream::default(),
            capture_incomplete: false,
        }),
        Err(error) => Err(error),
    }
}

fn drain(pipe: Option<impl Read>, limit: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        (&mut pipe).take(limit as u64).read_to_end(&mut bytes)?;
        io::copy(&mut pipe, &mut io::sink())?;
    }
    Ok(bytes)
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

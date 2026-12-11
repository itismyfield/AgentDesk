use std::{
    io::{self, Read},
    process::{Child, Output},
    sync::mpsc,
    time::Duration,
};

/// Wait for process output and kill the child process group on timeout.
pub fn wait_with_output_timeout(
    child: Child,
    timeout: Duration,
    label: &str,
) -> Result<Output, String> {
    wait_for_output(child, timeout, label, Child::wait_with_output)
        .map_err(|error| error.to_string())
}

/// Drain both pipes, retaining at most `limit` bytes per stream.
pub fn wait_with_bounded_output_timeout(
    child: Child,
    timeout: Duration,
    label: &str,
    limit: usize,
) -> io::Result<Output> {
    wait_for_output(child, timeout, label, move |mut child| {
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
    })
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

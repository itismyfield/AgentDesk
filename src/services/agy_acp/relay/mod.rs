//! Unix recorded ACP transport. The host that owns an execution supplies the child
//! with piped stdio. No admission route starts this service by default.

mod cancel;
mod idle;
mod journal;
pub mod launch;
#[cfg(test)]
mod normalization_tests;
pub mod output;
mod steering;
mod transport;

use std::collections::HashSet;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener as StdListener;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::watch;
use tokio::task::JoinSet;

pub(crate) use cancel::CancelExecution;
pub(super) use idle::sealed_quiet;
pub use journal::{
    Action, Direction, Entry, FORMAT_VERSION, Header, LOG, Prefix, Record, SOCKET, Span,
};
pub(crate) use steering::{SteerRequest, observe_steering_at_barrier};
pub use transport::Controller;
pub(crate) use transport::{cancel_execution, fence_steering, retire_idle, submit_steering};

use journal::{Journal, invalid};

#[derive(Deserialize, Serialize)]
struct Grant {
    epoch: u64,
    barrier: Span,
    digest: [u8; 32],
    #[serde(default)]
    steering: bool,
}

#[derive(Clone, Copy)]
struct Progress {
    end: u64,
    exited: bool,
    retiring: bool,
}

struct State {
    header: Header,
    log: Journal,
    seat: watch::Sender<u64>,
    steering: bool,
    progress: watch::Sender<Progress>,
    causes: HashSet<u64>,
    accepted: HashSet<String>,
    input_failed: bool,
    prompts: cancel::Prompts,
    idle: idle::Activity,
}

impl State {
    fn append(&mut self, record: Record) -> io::Result<Span> {
        let pos = self.log.append(&record)?;
        cancel::observe(&mut self.prompts, &record);
        self.idle
            .record(&record, pos.start, std::time::Instant::now());
        if matches!(record, Record::Inbound { .. } | Record::Intent { .. }) {
            self.causes.insert(pos.start);
        }
        self.progress.send_modify(|progress| {
            progress.end = pos.end;
            progress.exited |= matches!(record, Record::Exit { .. });
        });
        Ok(pos)
    }

    fn attach(
        &mut self,
        header: Header,
        steering: bool,
    ) -> io::Result<(Grant, watch::Receiver<u64>)> {
        if header != self.header || self.progress.borrow().exited || self.progress.borrow().retiring
        {
            return Err(invalid("relay attachment held"));
        }
        let frozen_epoch = *self.seat.borrow();
        let epoch = frozen_epoch
            .checked_add(1)
            .ok_or_else(|| invalid("relay epoch exhausted"))?;
        let span = self.append(Record::Barrier {
            frozen_epoch,
            epoch,
        })?;
        self.seat.send_replace(epoch);
        self.steering = steering;
        let grant = Grant {
            epoch,
            barrier: span,
            digest: self.log.digest(),
            steering,
        };
        Ok((grant, self.seat.subscribe()))
    }

    fn check_epoch(&self, epoch: u64) -> io::Result<()> {
        if *self.seat.borrow() != epoch
            || self.progress.borrow().exited
            || self.progress.borrow().retiring
        {
            return Err(invalid("relay controller fenced"));
        }
        Ok(())
    }

    fn intent(&mut self, epoch: u64, body: Value) -> io::Result<Span> {
        self.append(Record::Intent { epoch, body })
    }

    fn accept(&mut self, epoch: u64, action: Action) -> io::Result<Span> {
        if self.input_failed
            || action.key.is_empty()
            || self.accepted.contains(&action.key)
            || !self.causes.contains(&action.cause)
            || !action
                .raw
                .strip_suffix(b"\n")
                .is_some_and(|line| !line.contains(&b'\n'))
        {
            return Err(invalid("relay action held"));
        }
        let key = action.key.clone();
        let span = self.append(Record::Accepted { epoch, action })?;
        self.accepted.insert(key);
        Ok(span)
    }
}

#[derive(Clone)]
struct Shared(Arc<Mutex<State>>);

impl Shared {
    async fn with<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut State) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let shared = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = shared.lock().map_err(|_| invalid("relay state held"))?;
            op(&mut state)
        })
        .await?
    }

    async fn hold_on_error(
        &self,
        operation: impl Future<Output = io::Result<()>>,
    ) -> io::Result<()> {
        let result = operation.await;
        if result.is_err() {
            self.with(|s| {
                s.input_failed = true;
                Ok(())
            })
            .await?;
        }
        result
    }

    async fn append(&self, record: Record) -> io::Result<Span> {
        self.with(move |s| s.append(record)).await
    }
}

pub struct Relay {
    dir: PathBuf,
    listener: StdListener,
    header: Header,
    state: Shared,
    progress: watch::Receiver<Progress>,
}

impl Relay {
    fn inactive(dir: &Path, header: &Header) -> io::Result<bool> {
        match fs::symlink_metadata(dir) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
            Err(error) => Err(error),
            Ok(_) => {
                let mut prefix = Prefix::open(dir, header)?;
                let end = prefix.durable_end()?;
                sealed_quiet(prefix, end)
            }
        }
    }

    /// Claims a fresh directory under the host's trusted runtime root. A surviving execution's
    /// endpoint, partial log, or old pipe is never reused by a new pump.
    pub fn create(dir: &Path, header: Header) -> io::Result<Self> {
        let log = Journal::create(dir, &header)?;
        let path = dir.join(SOCKET);
        let listener = StdListener::bind(journal::socket_address(dir)?)?;
        listener.set_nonblocking(true)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        let (notify, progress) = watch::channel(Progress {
            end: log.end(),
            exited: false,
            retiring: false,
        });
        let state = State {
            header: header.clone(),
            log,
            seat: watch::channel(0).0,
            steering: false,
            progress: notify,
            causes: HashSet::new(),
            accepted: HashSet::new(),
            input_failed: false,
            prompts: cancel::Prompts::default(),
            idle: idle::Activity::new(std::time::Instant::now()),
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            listener,
            header,
            state: Shared(Arc::new(Mutex::new(state))),
            progress,
        })
    }

    pub async fn run(self, mut child: Child) -> io::Result<()> {
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| invalid("missing relay stdin"))?;
        let listener = UnixListener::from_std(self.listener)?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| invalid("missing relay stdout"))?;
        let mut retire = self.progress.clone();
        let wait = async {
            let status = tokio::select! {
                status = child.wait() => status,
                Ok(()) = async { retire.wait_for(|progress| progress.retiring).await.map(drop) } => {
                    match tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await {
                        Ok(status) => status,
                        Err(_) => {
                            match child.kill().await {
                                Ok(()) => child.wait().await,
                                Err(error) => Err(error),
                            }
                        }
                    }
                }
            };
            match status {
                Ok(status) => record_exit(&self.state, status).await,
                Err(error) => {
                    self.state
                        .with(|s| {
                            s.progress.send_modify(|p| p.exited = true);
                            Ok(())
                        })
                        .await?;
                    Err(error)
                }
            }
        };
        let lifetime = async {
            let (exit, output, input) = tokio::join!(
                wait,
                self.state.hold_on_error(capture(&mut stdout, &self.state)),
                self.state.hold_on_error(pump(
                    &self.dir,
                    &self.header,
                    stdin,
                    &self.state,
                    self.progress
                )),
            );
            exit?;
            output?;
            input?;
            self.state.append(Record::Seal).await?;
            Ok(())
        };
        tokio::pin!(lifetime);
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                result = &mut lifetime => return result,
                Some(_) = clients.join_next() => {},
                socket = accept_connection(&listener), if clients.len() < 16 => {
                    clients.spawn(transport::serve(socket, self.state.clone()));
                }
            }
        }
    }
}

async fn record_exit(shared: &Shared, status: ExitStatus) -> io::Result<()> {
    shared
        .with(move |s| {
            let result = s.append(Record::Exit {
                code: status.code(),
                signal: status.signal(),
            });
            // Even an unavailable journal must let the pump observe child exit.
            if result.is_err() {
                s.progress.send_modify(|p| p.exited = true);
            }
            result.map(|_| ())
        })
        .await
}

async fn accept_connection(listener: &UnixListener) -> tokio::net::UnixStream {
    loop {
        match listener.accept().await {
            Ok((socket, _)) => return socket,
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
}

async fn capture(stdout: &mut ChildStdout, shared: &Shared) -> io::Result<()> {
    let mut source = BufReader::new(stdout);
    loop {
        let mut raw = Vec::new();
        if source.read_until(b'\n', &mut raw).await? == 0 {
            return Ok(());
        }
        shared.append(Record::Inbound { raw }).await?;
    }
}

async fn pump(
    dir: &Path,
    header: &Header,
    mut stdin: ChildStdin,
    shared: &Shared,
    mut progress: watch::Receiver<Progress>,
) -> io::Result<()> {
    let dir = dir.to_owned();
    let header = header.clone();
    let mut reader = tokio::task::spawn_blocking(move || Prefix::open(&dir, &header)).await??;
    let mut writable = true;
    loop {
        let frontier = *progress.borrow_and_update();
        if frontier.retiring {
            return Ok(());
        }
        // Only this pump advances this cursor. A wake can coalesce arbitrarily many appends.
        let (next, pending) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            while let Some(entry) = reader.next_until(frontier.end)? {
                if let Record::Accepted { action, .. } = entry.record {
                    return Ok((reader, Some((entry.span.start, action.raw))));
                }
            }
            Ok((reader, None))
        })
        .await??;
        reader = next;
        if let Some((accepted_start, raw)) = pending {
            if writable && !progress.borrow().exited {
                writable = tokio::select! {
                    biased;
                    res = stdin.write_all(&raw) => res.is_ok(),
                    _ = progress.wait_for(|p| p.exited) => false,
                };
            } else {
                writable = false;
            }
            let complete = writable;
            shared
                .with(move |s| {
                    s.input_failed |= !complete;
                    s.append(Record::WriteResult {
                        accepted_start,
                        complete,
                    })
                })
                .await?;
        } else if frontier.exited {
            return Ok(());
        } else {
            progress
                .changed()
                .await
                .map_err(|_| invalid("relay journal closed"))?;
        }
    }
}

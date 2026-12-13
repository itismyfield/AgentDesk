//! A controller owns only its connection. Incomplete frames and unanswered requests
//! can be resolved against the prefix after the next attachment's Barrier.

use std::io;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use super::journal::{check_socket, invalid};
use super::{Action, CancelExecution, Grant, Header, Prefix, Record, SOCKET, Shared, Span};

const MAX_FRAME: usize = 64 << 20;

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
enum Request {
    Attach(Header),
    Cancel(CancelExecution),
    Retire { header: Header, end: u64 },
    Intent(Value),
    Accept(Action),
    Frontier,
    After(u64),
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "result", content = "data", rename_all = "snake_case")]
enum Reply {
    Attached(Grant),
    Cancelled(bool),
    Retiring(bool),
    Recorded(Span),
    Frontier(u64),
    Held,
}

async fn read<T: DeserializeOwned>(socket: &mut UnixStream) -> io::Result<T> {
    let len = socket.read_u32().await? as usize;
    if len > MAX_FRAME {
        return Err(invalid("relay frame too large"));
    }
    let mut bytes = Vec::new();
    (&mut *socket)
        .take(len as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() != len {
        return Err(invalid("incomplete relay frame"));
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid("invalid relay frame"))
}

async fn write(socket: &mut UnixStream, value: &impl Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_FRAME {
        return Err(invalid("relay frame too large"));
    }
    socket.write_u32(bytes.len() as u32).await?;
    socket.write_all(&bytes).await
}

fn same_user(socket: &UnixStream) -> io::Result<()> {
    if socket.peer_cred()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "foreign relay peer",
        ));
    }
    Ok(())
}

pub(super) async fn serve(mut socket: UnixStream, shared: Shared) -> io::Result<()> {
    same_user(&socket)?;
    let first = tokio::time::timeout(Duration::from_secs(10), read(&mut socket)).await??;
    if let Request::Cancel(execution) = first {
        let sent = shared.with(move |state| state.cancel(execution)).await?;
        return write(&mut socket, &Reply::Cancelled(sent)).await;
    }
    if let Request::Retire { header, end } = first {
        let admitted = shared
            .with(move |state| Ok(state.retire_idle(&header, end, std::time::Instant::now())))
            .await?;
        return write(&mut socket, &Reply::Retiring(admitted)).await;
    }
    let Request::Attach(header) = first else {
        return Err(invalid("expected relay attach"));
    };
    let (grant, mut seat) = shared.with(move |s| s.attach(header)).await?;
    let epoch = grant.epoch;
    let requests = async {
        write(&mut socket, &Reply::Attached(grant)).await?;
        loop {
            let req = read(&mut socket).await?;
            if let Request::After(end) = req {
                let mut progress = shared
                    .with(move |state| {
                        state.check_epoch(epoch)?;
                        if end > state.log.end() {
                            return Err(invalid("agy relay reader has a foreign frontier"));
                        }
                        Ok(state.progress.subscribe())
                    })
                    .await?;
                let next = *progress
                    .wait_for(|frontier| frontier.end > end || frontier.exited || frontier.retiring)
                    .await
                    .map_err(|_| invalid("agy relay progress ended"))?;
                if next.end <= end {
                    return Err(invalid("agy relay has no later committed frame"));
                }
                write(&mut socket, &Reply::Frontier(next.end)).await?;
                continue;
            }
            let outcome = shared
                .with(move |s| {
                    s.check_epoch(epoch)?;
                    match req {
                        Request::Intent(body) => s.intent(epoch, body).map(Reply::Recorded),
                        Request::Accept(action) => s.accept(epoch, action).map(Reply::Recorded),
                        Request::Frontier => Ok(Reply::Frontier(s.log.end())),
                        Request::Attach(_)
                        | Request::Cancel(_)
                        | Request::Retire { .. }
                        | Request::After(_) => Err(invalid("connection already attached")),
                    }
                })
                .await;
            match outcome {
                Ok(reply) => write(&mut socket, &reply).await?,
                Err(error) => {
                    write(&mut socket, &Reply::Held).await?;
                    return Err(error);
                }
            }
        }
    };
    tokio::select! {
        biased;
        _ = seat.wait_for(|current| *current != epoch) => Ok(()),
        result = requests => result,
    }
}

pub(crate) async fn cancel_execution(dir: &Path, execution: CancelExecution) -> io::Result<bool> {
    check_socket(dir)?;
    let mut socket = UnixStream::connect(dir.join(SOCKET)).await?;
    same_user(&socket)?;
    write(&mut socket, &Request::Cancel(execution)).await?;
    match read(&mut socket).await? {
        Reply::Cancelled(sent) => Ok(sent),
        _ => Err(invalid("unexpected relay cancel reply")),
    }
}

pub(crate) async fn retire_idle(dir: &Path, header: Header, end: u64) -> io::Result<bool> {
    tokio::time::timeout(Duration::from_secs(10), async {
        check_socket(dir)?;
        let mut socket = UnixStream::connect(dir.join(SOCKET)).await?;
        same_user(&socket)?;
        write(&mut socket, &Request::Retire { header, end }).await?;
        match read(&mut socket).await? {
            Reply::Retiring(admitted) => Ok(admitted),
            _ => Err(invalid("unexpected relay retirement reply")),
        }
    })
    .await?
}

pub struct Controller {
    socket: Option<UnixStream>,
    barrier: Span,
}

impl Controller {
    pub async fn attach(dir: &Path, header: &Header) -> io::Result<Self> {
        check_socket(dir)?;
        let mut socket = UnixStream::connect(dir.join(SOCKET)).await?;
        same_user(&socket)?;
        write(&mut socket, &Request::Attach(header.clone())).await?;
        let Reply::Attached(Grant {
            epoch,
            barrier,
            digest,
        }) = read(&mut socket).await?
        else {
            return Err(invalid("relay attach held"));
        };
        if barrier.log_id != header.log_id {
            return Err(invalid("foreign relay barrier"));
        }
        let dir = dir.to_owned();
        let expected = header.clone();
        tokio::task::spawn_blocking(move || {
            let mut reader = Prefix::open(&dir, &expected)?;
            while let Some(entry) = reader.next_until(barrier.end)? {
                if entry.span == barrier
                    && reader.digest() == digest
                    && matches!(entry.record, Record::Barrier { epoch: e, frozen_epoch }
                    if e == epoch && frozen_epoch.checked_add(1) == Some(epoch))
                {
                    return Ok(());
                }
            }
            Err(invalid("unverified relay barrier"))
        })
        .await??;
        Ok(Self {
            socket: Some(socket),
            barrier,
        })
    }

    pub fn barrier(&self) -> Span {
        self.barrier
    }

    async fn exchange(&mut self, req: Request) -> io::Result<Reply> {
        // Cancellation, a partial write or a lost ACK consumes this connection.
        let mut socket = self
            .socket
            .take()
            .ok_or_else(|| invalid("reattach to verify relay prefix"))?;
        write(&mut socket, &req).await?;
        let reply = read(&mut socket).await?;
        if matches!(reply, Reply::Held) {
            return Err(invalid("relay request held"));
        }
        self.socket = Some(socket);
        Ok(reply)
    }

    pub async fn intent(&mut self, body: Value) -> io::Result<Span> {
        self.record(Request::Intent(body)).await
    }

    pub async fn accept(&mut self, action: Action) -> io::Result<Span> {
        self.record(Request::Accept(action)).await
    }

    async fn record(&mut self, req: Request) -> io::Result<Span> {
        match self.exchange(req).await? {
            Reply::Recorded(span)
                if span.log_id == self.barrier.log_id && span.start >= self.barrier.end =>
            {
                Ok(span)
            }
            _ => {
                self.socket = None;
                Err(invalid("unexpected relay receipt"))
            }
        }
    }

    pub(crate) async fn after(&mut self, end: u64) -> io::Result<u64> {
        match self.exchange(Request::After(end)).await? {
            Reply::Frontier(next) if next > end && next >= self.barrier.end => Ok(next),
            _ => {
                self.socket = None;
                Err(invalid("unexpected relay progress evidence"))
            }
        }
    }

    pub async fn frontier(&mut self) -> io::Result<u64> {
        match self.exchange(Request::Frontier).await? {
            Reply::Frontier(end) if end >= self.barrier.end => Ok(end),
            _ => {
                self.socket = None;
                Err(invalid("unexpected relay frontier"))
            }
        }
    }
}

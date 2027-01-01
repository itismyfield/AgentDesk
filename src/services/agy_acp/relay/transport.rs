use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::UnixStream as Client;
#[cfg(unix)]
pub(super) use tokio::net::UnixStream as Server;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeClient as Client;
#[cfg(windows)]
pub(super) use tokio::net::windows::named_pipe::NamedPipeServer as Server;

use super::cancel::{PromptStop, PromptStopProgress};
#[cfg(windows)]
use super::journal;
#[cfg(unix)]
use super::journal::check_socket;
use super::journal::invalid;
use super::steering::SteerRequest;
use super::{Action, CancelExecution, Grant, Header, Prefix, Record, Shared, Span};

#[cfg(windows)]
use crate::services::platform::private_file::windows::{self, owner_only};
use crate::services::tui_o::store::agy_delivery::TurnKey;

const MAX_FRAME: usize = 64 << 20;

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
enum Request {
    Attach(Header),
    AttachWithoutSteering(Header),
    Recover(Header),
    FenceSteering {
        header: Header,
        epoch: u64,
        key: TurnKey,
        message: u64,
    },
    Cancel(CancelExecution),
    StopPrompt(PromptStop),
    Steer(SteerRequest),
    CheckQuiet {
        header: Header,
        end: u64,
    },
    RetireQuiet {
        header: Header,
        end: u64,
    },
    Retire {
        header: Header,
        end: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idle_seconds: Option<u64>,
    },
    Close(Header),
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
    Steered(bool),
    Retiring(bool),
    Recorded(Span),
    Frontier(u64),
    Held,
}

async fn read<T: DeserializeOwned>(
    socket: &mut (impl tokio::io::AsyncRead + Unpin),
) -> io::Result<T> {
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

async fn write(
    socket: &mut (impl tokio::io::AsyncWrite + Unpin),
    value: &impl Serialize,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    if bytes.len() > MAX_FRAME {
        return Err(invalid("relay frame too large"));
    }
    socket.write_u32(bytes.len() as u32).await?;
    socket.write_all(&bytes).await
}

#[cfg(unix)]
fn same_user(socket: &Client) -> io::Result<()> {
    if socket.peer_cred()?.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "foreign relay peer",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) async fn connect(dir: &Path) -> io::Result<Client> {
    let socket = Client::connect(check_socket(dir)?).await?;
    same_user(&socket)?;
    Ok(socket)
}

#[cfg(windows)]
fn pipe_name(id: uuid::Uuid) -> String {
    format!(r"\\.\pipe\agentdesk-agy-{id}")
}

#[cfg(windows)]
pub(super) struct Listener {
    name: String,
    pending: Server,
}

#[cfg(windows)]
impl Listener {
    fn create(name: &str, first: bool) -> io::Result<Server> {
        use tokio::net::windows::named_pipe::ServerOptions;
        owner_only(|attrs| {
            // SAFETY: attrs and its descriptor remain valid until CreateNamedPipe returns.
            unsafe {
                ServerOptions::new()
                    .first_pipe_instance(first)
                    .reject_remote_clients(true)
                    .create_with_security_attributes_raw(name, std::ptr::from_mut(attrs).cast())
            }
        })
    }

    pub(super) fn bind(dir: &Path) -> io::Result<Self> {
        let id = uuid::Uuid::new_v4();
        let name = pipe_name(id);
        let pending = Self::create(&name, true)?;
        journal::publish_pipe(dir, id)?;
        Ok(Self { name, pending })
    }

    pub(super) async fn accept(&mut self) -> io::Result<Server> {
        self.pending.connect().await?;
        let next = Self::create(&self.name, false)?;
        Ok(std::mem::replace(&mut self.pending, next))
    }
}

#[cfg(windows)]
pub(super) async fn connect(dir: &Path) -> io::Result<Client> {
    use tokio::net::windows::named_pipe::ClientOptions;
    use windows_sys::Win32::{Foundation::ERROR_PIPE_BUSY, System::Pipes::WaitNamedPipeW};
    let name = pipe_name(journal::pipe_id(dir)?);
    let socket = match ClientOptions::new().open(&name) {
        Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
            let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
            tokio::task::spawn_blocking(move || {
                // SAFETY: wide is a terminated pipe name owned by the blocking task.
                if unsafe { WaitNamedPipeW(wide.as_ptr(), 0) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            })
            .await??;
            ClientOptions::new().open(name)?
        }
        result => result?,
    };
    windows::verify(&socket)?;
    Ok(socket)
}

pub(super) async fn serve(mut socket: Server, shared: Shared) -> io::Result<()> {
    #[cfg(unix)]
    same_user(&socket)?;
    let first = tokio::time::timeout(Duration::from_secs(10), read(&mut socket)).await??;
    if let Request::Cancel(execution) = first {
        let sent = shared.with(move |state| state.cancel(execution)).await?;
        return write(&mut socket, &Reply::Cancelled(sent)).await;
    }
    if let Request::StopPrompt(stop) = first {
        let sent = stop_prompt(&shared, stop).await?;
        return write(&mut socket, &Reply::Cancelled(sent)).await;
    }
    if let Request::Steer(request) = first {
        let accepted = shared.with(move |state| state.steer(request)).await?;
        return write(&mut socket, &Reply::Steered(accepted)).await;
    }
    if let Request::CheckQuiet { header, end } = first {
        let ready = shared
            .with(move |state| Ok(state.can_retire_quiet(&header, end)))
            .await?;
        return write(&mut socket, &Reply::Retiring(ready)).await;
    }
    if let Request::RetireQuiet { header, end } = first {
        let admitted = shared
            .with(move |state| Ok(state.retire_quiet(&header, end)))
            .await?;
        return write(&mut socket, &Reply::Retiring(admitted)).await;
    }
    if let Request::Retire {
        header,
        end,
        idle_seconds,
    } = first
    {
        let limit = idle_seconds
            .map(Duration::from_secs)
            .unwrap_or_else(|| crate::config::SessionIdleConfig::default().close_after());
        let admitted = shared
            .with(move |state| {
                Ok(state.retire_idle(&header, end, std::time::Instant::now(), limit))
            })
            .await?;
        return write(&mut socket, &Reply::Retiring(admitted)).await;
    }
    if let Request::Close(header) = first {
        let closing = shared.with(move |state| state.close(&header)).await?;
        return write(&mut socket, &Reply::Retiring(closing)).await;
    }
    if let Request::FenceSteering {
        header,
        epoch,
        key,
        message,
    } = first
    {
        let end = shared
            .with(move |state| state.fence_steering(&header, epoch, key, message))
            .await?;
        return write(&mut socket, &Reply::Frontier(end)).await;
    }
    let (header, vacant, steering) = match first {
        Request::Attach(header) => (header, false, true),
        Request::AttachWithoutSteering(header) => (header, false, false),
        Request::Recover(header) => (header, true, true),
        _ => return Err(invalid("expected relay attach")),
    };
    let grant = shared
        .with(move |state| {
            if vacant && state.seat.receiver_count() != 0 {
                return Ok(None);
            }
            state.attach(header, steering).map(Some)
        })
        .await?;
    let Some((grant, mut seat)) = grant else {
        return write(&mut socket, &Reply::Held).await;
    };
    let epoch = grant.epoch;
    let requests = async {
        write(&mut socket, &Reply::Attached(grant)).await?;
        loop {
            let req = read(&mut socket).await?;
            if let Request::After(end) = req {
                let mut progress = shared
                    .with(move |state| {
                        if end > state.frontier(epoch)? {
                            return Err(invalid("agy relay reader has a foreign frontier"));
                        }
                        Ok(state.progress.subscribe())
                    })
                    .await?;
                let next = tokio::select! {
                    next = progress.wait_for(|frontier| frontier.end > end) => {
                        next.map_err(|_| invalid("agy relay progress ended"))?.end
                    }
                    closed = wait_disconnected(&socket) => return closed,
                };
                write(&mut socket, &Reply::Frontier(next)).await?;
                continue;
            }
            let outcome = shared
                .with(move |s| match req {
                    Request::Intent(body) => {
                        s.check_epoch(epoch)?;
                        s.intent(epoch, body).map(Reply::Recorded)
                    }
                    Request::Accept(action) => {
                        s.check_epoch(epoch)?;
                        s.accept(epoch, action).map(Reply::Recorded)
                    }
                    Request::Frontier => s.frontier(epoch).map(Reply::Frontier),
                    Request::Attach(_)
                    | Request::AttachWithoutSteering(_)
                    | Request::Recover(_)
                    | Request::FenceSteering { .. }
                    | Request::Cancel(_)
                    | Request::StopPrompt(_)
                    | Request::Steer(_)
                    | Request::CheckQuiet { .. }
                    | Request::RetireQuiet { .. }
                    | Request::Retire { .. }
                    | Request::Close(_)
                    | Request::After(_) => Err(invalid("connection already attached")),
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
    let result = tokio::select! {
        biased;
        _ = seat.wait_for(|current| *current != epoch) => Ok(()),
        result = requests => result,
    };
    shared
        .with(move |state| {
            state.progress.send_if_modified(|progress| {
                if progress.setup_at.is_some_and(|setup| setup.epoch == epoch) {
                    progress.retiring = true;
                    return true;
                }
                false
            });
            Ok(())
        })
        .await?;
    result
}

async fn wait_disconnected(socket: &Server) -> io::Result<()> {
    let mut bytes = [0];
    loop {
        socket.readable().await?;
        match socket.try_read(&mut bytes) {
            Ok(0) => return Ok(()),
            Ok(_) => return Err(invalid("relay controller request is already in flight")),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
            Err(error) => return Err(error),
        }
    }
}

async fn stop_prompt(shared: &Shared, stop: PromptStop) -> io::Result<bool> {
    let request = stop.clone();
    let mut progress = match shared
        .with(move |state| state.stop_prompt(&request))
        .await?
    {
        PromptStopProgress::Rejected => return Ok(false),
        PromptStopProgress::Accepted => return Ok(true),
        PromptStopProgress::Writing(progress) => progress,
    };
    let grace = crate::services::process::stream_child::EXIT_POLL;
    let written = async {
        loop {
            drop(progress.borrow_and_update());
            let request = stop.clone();
            if let Some(retiring) = shared
                .with(move |state| Ok(state.finish_prompt_stop(&request, false)))
                .await?
            {
                return Ok(retiring);
            }
            progress
                .changed()
                .await
                .map_err(|_| invalid("agy relay progress ended"))?;
        }
    };
    match tokio::time::timeout(grace, written).await {
        Ok(result) => result,
        Err(_) => {
            shared
                .with(move |state| Ok(state.finish_prompt_stop(&stop, true).unwrap_or(false)))
                .await
        }
    }
}

pub(super) struct PromptControl(PromptStop);

impl PromptControl {
    pub(super) async fn stop(
        &self,
        dir: &Path,
        force: bool,
        (explicit, clear): (bool, bool),
    ) -> io::Result<bool> {
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut socket = connect(dir).await?;
            write(
                &mut socket,
                &Request::StopPrompt(PromptStop {
                    force,
                    explicit,
                    clear,
                    ..self.0.clone()
                }),
            )
            .await?;
            match read(&mut socket).await? {
                Reply::Cancelled(sent) => Ok(sent),
                _ => Err(invalid("unexpected relay prompt stop reply")),
            }
        })
        .await?
    }
}

pub(crate) async fn cancel_execution(dir: &Path, execution: CancelExecution) -> io::Result<bool> {
    let mut socket = connect(dir).await?;
    write(&mut socket, &Request::Cancel(execution)).await?;
    match read(&mut socket).await? {
        Reply::Cancelled(sent) => Ok(sent),
        _ => Err(invalid("unexpected relay cancel reply")),
    }
}

pub async fn submit_steering(
    dir: &Path,
    request: SteerRequest,
    started: &AtomicBool,
) -> io::Result<bool> {
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut socket = connect(dir).await?;
        started.store(true, Ordering::Relaxed);
        write(&mut socket, &Request::Steer(request)).await?;
        match read(&mut socket).await? {
            Reply::Steered(accepted) => Ok(accepted),
            _ => Err(invalid("unexpected steering acknowledgement")),
        }
    })
    .await?
}

pub(crate) async fn fence_steering(
    dir: &Path,
    header: Header,
    epoch: u64,
    key: TurnKey,
    message: u64,
) -> io::Result<u64> {
    tokio::time::timeout(Duration::from_secs(2), async {
        let mut socket = connect(dir).await?;
        write(
            &mut socket,
            &Request::FenceSteering {
                header,
                epoch,
                key,
                message,
            },
        )
        .await?;
        match read(&mut socket).await? {
            Reply::Frontier(end) => Ok(end),
            _ => Err(invalid("unexpected steering fence acknowledgement")),
        }
    })
    .await?
}

pub(crate) async fn retire_idle(dir: &Path, header: Header, end: u64) -> io::Result<bool> {
    let idle_seconds = Some(crate::config::session_idle().close_after().as_secs());
    retire(
        dir,
        Request::Retire {
            header,
            end,
            idle_seconds,
        },
    )
    .await
}

pub(crate) async fn check_quiet(dir: &Path, header: Header, end: u64) -> io::Result<bool> {
    retire(dir, Request::CheckQuiet { header, end }).await
}

pub async fn retire_quiet(dir: &Path, header: Header, end: u64) -> io::Result<bool> {
    retire(dir, Request::RetireQuiet { header, end }).await
}

pub(crate) async fn close(dir: &Path, header: Header) -> io::Result<bool> {
    retire(dir, Request::Close(header)).await
}

async fn retire(dir: &Path, request: Request) -> io::Result<bool> {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut socket = connect(dir).await?;
        write(&mut socket, &request).await?;
        match read(&mut socket).await? {
            Reply::Retiring(admitted) => Ok(admitted),
            _ => Err(invalid("unexpected relay retirement reply")),
        }
    })
    .await?
}

pub struct Controller {
    socket: Option<Client>,
    barrier: Span,
    epoch: u64,
    steering: bool,
}

impl Controller {
    pub async fn attach(dir: &Path, header: &Header) -> io::Result<Self> {
        Self::attach_for_turn(dir, header, true).await
    }

    pub(super) async fn attach_for_turn(
        dir: &Path,
        header: &Header,
        steering: bool,
    ) -> io::Result<Self> {
        let request = if steering {
            Request::Attach(header.clone())
        } else {
            Request::AttachWithoutSteering(header.clone())
        };
        Self::attach_mode(dir, header, request)
            .await?
            .ok_or_else(|| invalid("relay attach held"))
    }

    pub(super) async fn attach_for_recovery(
        dir: &Path,
        header: &Header,
    ) -> io::Result<Option<Self>> {
        Self::attach_mode(dir, header, Request::Recover(header.clone())).await
    }

    async fn attach_mode(
        dir: &Path,
        header: &Header,
        request: Request,
    ) -> io::Result<Option<Self>> {
        let mut socket = connect(dir).await?;
        write(&mut socket, &request).await?;
        let Grant {
            epoch,
            barrier,
            digest,
            steering,
        } = match read(&mut socket).await? {
            Reply::Attached(grant) => grant,
            Reply::Held => return Ok(None),
            _ => return Err(invalid("relay attach held")),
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
        Ok(Some(Self {
            socket: Some(socket),
            barrier,
            epoch,
            steering,
        }))
    }

    pub(super) fn prompt_control(&self, header: &Header, id: u64, key: String) -> PromptControl {
        PromptControl(PromptStop {
            header: header.clone(),
            epoch: self.epoch,
            id,
            key,
            force: false,
            explicit: false,
            clear: false,
        })
    }

    pub(super) fn steering_epoch(&self) -> Option<u64> {
        self.steering.then_some(self.epoch)
    }

    pub fn barrier(&self) -> Span {
        self.barrier
    }

    async fn exchange(&mut self, req: Request) -> io::Result<Reply> {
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

    pub async fn after(&mut self, end: u64) -> io::Result<u64> {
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

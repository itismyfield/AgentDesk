mod cancel;
mod idle;
mod journal;
pub mod launch;
#[cfg(all(unix, any(test, feature = "test-support")))]
#[path = "../lifecycle_tests.rs"]
pub mod lifecycle_tests;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod normalization_tests;
pub mod output;
mod steering;
mod transport;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::net::UnixListener as StdListener;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixListener as Listener;
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout};
#[cfg(windows)]
use transport::Listener;

use crate::services::process::child_group::EXIT_DRAIN;
#[cfg(unix)]
use crate::services::process::child_group::UnreapedChild;
#[cfg(unix)]
use crate::services::process::reaping::ReapingChild;

pub(crate) use cancel::CancelExecution;
pub use idle::sealed_quiet;
pub(super) use idle::{at_rest, background, ended};
pub use journal::{
    Action, Direction, Entry, FORMAT_VERSION, Header, LOG, Prefix, Record, SOCKET, Span,
};
pub(crate) use steering::observe_steering_at_barrier;
pub use steering::{SteerRequest, Steered, steering_outcome};
pub use transport::Controller;
pub(crate) use transport::{cancel_execution, check_quiet, close, fence_steering, retire_idle};
pub use transport::{retire_quiet, submit_steering};

use crate::services::tui_o::store::{publish_private, replace_private};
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
    cancel_at: Option<(u64, Instant)>,
    setup_at: Option<idle::SetupDeadline>,
}

pub type ToolResultObserver = fn(session: &str, update: &Value);

struct State {
    on_tool_result: ToolResultObserver,
    header: Header,
    runtime_root: PathBuf,
    workspace: PathBuf,
    log: Journal,
    seat: watch::Sender<u64>,
    steering: bool,
    progress: watch::Sender<Progress>,
    causes: HashSet<u64>,
    accepted: HashSet<String>,
    upload_reads: HashMap<String, bool>,
    streaming: Option<[Value; 3]>,
    stdout_closed: bool,
    input_failed: bool,
    prompts: cancel::Prompts,
    idle: idle::Activity,
}

fn capture_images(
    root: &Path,
    workspace: &Path,
    channel: u64,
    update: &Value,
    upload_reads: &mut HashMap<String, bool>,
) -> Value {
    use super::protocol::ToolCall;
    use crate::services::image_format::{
        MAX_IMAGE_BYTES, check_bytes, encoded_fits, is_private_image, is_user_upload,
    };
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;
    use std::io::Read;

    let call = ToolCall::from_update(update);
    if call.id.is_empty() {
        return Value::Null;
    }
    let locations = || update["locations"].as_array().into_iter().flatten();
    let located = || {
        locations()
            .filter_map(|location| location["path"].as_str())
            .map(Path::new)
    };
    let private = located()
        .chain(
            ["file_path", "path"]
                .into_iter()
                .filter_map(|key| call.raw_input.get(key)?.as_str())
                .map(Path::new)
                .filter(|path| path.is_absolute() || call.kind == Some("read")),
        )
        .any(|path| is_private_image(root, &workspace.join(path)));
    if private || located().any(|path| is_user_upload(root, channel, path)) {
        *upload_reads.entry(call.id.to_owned()).or_default() |= private;
    }
    if call.status != Some("completed") || upload_reads.get(call.id) == Some(&true) {
        return Value::Null;
    }
    let inline = |part: &Value| {
        let image = part
            .get("content")
            .filter(|image| image["type"] == "image")?;
        let data = image["data"]
            .as_str()
            .filter(|data| encoded_fits(data.len()))?;
        Some(json!({"type":"image","media_type":image["mimeType"].as_str()?,"data":data}))
    };
    let parts = update["content"]
        .as_array()
        .filter(|_| !upload_reads.contains_key(call.id));
    let capture = |location: &Value| {
        let path = Path::new(location["path"].as_str()?);
        if !path.is_absolute() {
            return None;
        }
        let path = path.canonicalize().ok()?;
        if is_private_image(root, &path) || is_user_upload(root, channel, &path) {
            return None;
        }
        let mut options = std::fs::File::options();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            libc::O_NONBLOCK | libc::O_NOFOLLOW,
        );
        let mut file = options.open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > MAX_IMAGE_BYTES as u64 {
            return None;
        }
        let mut bytes = Vec::new();
        file.by_ref().take(12).read_to_end(&mut bytes).ok()?;
        let mime = ["image/png", "image/jpeg", "image/gif", "image/webp"]
            .into_iter()
            .find(|mime| check_bytes(mime, &bytes).is_ok())?;
        file.take((MAX_IMAGE_BYTES - bytes.len()) as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        check_bytes(mime, &bytes).ok()?;
        Some(json!({"type":"image","media_type":mime,"data":STANDARD.encode(bytes)}))
    };
    let content: Vec<_> = parts
        .into_iter()
        .flatten()
        .filter_map(inline)
        .chain(locations().filter_map(capture))
        .collect();
    if content.is_empty() {
        Value::Null
    } else {
        json!({"call_id":call.id,"content":content})
    }
}

struct Ready {
    record: Record,
    frame: Option<Value>,
    observed_ms: Option<i64>,
    tool_ended: bool,
    streamed: bool,
}

impl State {
    fn append(&mut self, record: Record) -> io::Result<Span> {
        let ready = self.ready(record);
        let pos = self.log.append_at(&ready.record, ready.observed_ms)?;
        self.appended(ready, pos);
        Ok(pos)
    }

    fn receive(&mut self, lines: Vec<Vec<u8>>) -> io::Result<bool> {
        let mut batch = Vec::new();
        for raw in lines {
            let ready = self.ready(Record::Inbound {
                tool_images: Value::Null,
                raw,
                terminal_at: None,
            });
            let numbered = ready.frame.as_ref().is_some_and(|f| f.get("id").is_some());
            batch.push(ready);
            if numbered {
                self.commit(std::mem::take(&mut batch), replace_private)?;
            }
        }
        self.commit(batch, publish_private)?;
        Ok(self.log.unsaved())
    }

    fn commit(
        &mut self,
        batch: Vec<Ready>,
        replace: fn(&Path, &[u8]) -> io::Result<()>,
    ) -> io::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let records = batch
            .iter()
            .map(|ready| (&ready.record, ready.observed_ms, ready.streamed));
        let spans = self.log.append_all(records, replace)?;
        for (ready, pos) in batch.into_iter().zip(spans) {
            self.appended(ready, pos);
        }
        Ok(())
    }

    fn ready(&mut self, mut record: Record) -> Ready {
        let frame = self.prompts.frame(&mut record);
        let agy = self.idle.dialect() == super::dialect::Dialect::Agy;
        let update = frame
            .as_ref()
            .filter(|frame| {
                matches!(record, Record::Inbound { .. }) && frame["method"] == "session/update"
            })
            .map(|frame| &frame["params"]["update"]);
        let tool_ended = agy
            && update.is_some_and(|update| {
                update["sessionUpdate"] == "tool_call_update"
                    && super::wire::tool_open(false, update["status"].as_str()) == Some(false)
            });
        let kind = update.and_then(|u| u["sessionUpdate"].as_str());
        let tool = tool_ended || kind == Some("tool_call");
        let dialect = self.idle.dialect();
        let observed_ms = (matches!(record, Record::Accepted { .. } | Record::Seal)
            || update.is_some_and(|u| dialect.turn_over(u) || dialect.turn_task(u) == Some(false))
            || tool
            || frame
                .as_ref()
                .is_some_and(|f| f["method"] == "elicitation/create")
            || kind == Some("subagent_update")
                && self.idle.dialect() == super::dialect::Dialect::Codex
            || matches!(kind, Some("agent_message_chunk" | "agent_thought_chunk"))
                && !self.idle.has_open_prompt())
        .then(|| chrono::Utc::now().timestamp_millis());
        if matches!(kind, Some("tool_call" | "tool_call_update"))
            && let Record::Inbound { tool_images, .. } = &mut record
            && let Some(frame) = &frame
        {
            *tool_images = capture_images(
                &self.runtime_root,
                &self.workspace,
                self.header.destination,
                &frame["params"]["update"],
                &mut self.upload_reads,
            );
        }
        let streaming = update
            .filter(|update| {
                matches!(kind, Some("agent_message_chunk" | "agent_thought_chunk"))
                    && update["content"]["type"] == "text"
                    && !dialect.turn_over(update)
                    && dialect.turn_task(update).is_none()
            })
            .zip(frame.as_ref())
            .map(|(update, frame)| {
                [
                    &update["sessionUpdate"],
                    &update["messageId"],
                    &frame["params"]["sessionId"],
                ]
                .map(Value::clone)
            });
        let streamed = streaming.is_some() && streaming == self.streaming;
        self.streaming = streaming;
        Ready {
            record,
            frame,
            observed_ms,
            tool_ended,
            streamed,
        }
    }

    fn appended(&mut self, ready: Ready, pos: Span) {
        let Ready { record, frame, .. } = ready;
        if let Some(frame) = frame.as_ref().filter(|_| ready.tool_ended)
            && let Some(session) = frame["params"]["sessionId"].as_str()
        {
            (self.on_tool_result)(session, &frame["params"]["update"]);
        }
        cancel::observe(&mut self.prompts, &record, frame.as_ref());
        self.idle
            .record(&record, pos.start, std::time::Instant::now());
        if matches!(record, Record::Inbound { .. } | Record::Intent { .. }) {
            self.causes.insert(pos.start);
        }
        self.progress.send_modify(|progress| {
            progress.end = pos.end;
            progress.setup_at = self
                .idle
                .setup_deadline()
                .filter(|setup| setup.epoch == *self.seat.borrow());
            progress.exited |= matches!(record, Record::Exit { .. });
            if progress
                .cancel_at
                .is_some_and(|(id, _)| !self.prompts.owns_cancel(id))
            {
                progress.cancel_at = None;
            }
        });
    }

    fn attach(
        &mut self,
        header: Header,
        steering: bool,
    ) -> io::Result<(Grant, watch::Receiver<u64>)> {
        let progress = *self.progress.borrow();
        if header != self.header
            || self.stdout_closed
            || progress.exited
            || progress.retiring
            || progress.setup_at.is_some()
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

    fn frontier(&self, epoch: u64) -> io::Result<u64> {
        if *self.seat.borrow() != epoch {
            return Err(invalid("relay controller fenced"));
        }
        Ok(self.log.end())
    }

    fn check_epoch(&self, epoch: u64) -> io::Result<()> {
        self.frontier(epoch)?;
        let progress = self.progress.borrow();
        if self.stdout_closed || progress.exited || progress.retiring {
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
            || self.accepted.contains(action.dedup_key())
            || !self.causes.contains(&action.cause)
            || !action
                .raw
                .strip_suffix(b"\n")
                .is_some_and(|line| !line.contains(&b'\n'))
        {
            return Err(invalid("relay action held"));
        }
        let key = action.dedup_key().to_owned();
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
    #[cfg(unix)]
    listener: StdListener,
    #[cfg(unix)]
    _pane: Option<journal::PaneSocket>,
    header: Header,
    state: Shared,
    progress: watch::Receiver<Progress>,
}

enum RelayChild {
    Tokio(Child),
    #[cfg(unix)]
    Std(ReapingChild),
}

impl RelayChild {
    #[cfg(unix)]
    fn pid(&self) -> io::Result<u32> {
        match self {
            Self::Tokio(child) => child.id().ok_or_else(|| invalid("missing relay child")),
            Self::Std(child) => Ok(child.id()),
        }
    }

    fn pipes(&mut self) -> io::Result<(ChildStdin, ChildStdout)> {
        let missing = || invalid("missing relay stdio");
        match self {
            Self::Tokio(child) => Ok((
                child.stdin.take().ok_or_else(missing)?,
                child.stdout.take().ok_or_else(missing)?,
            )),
            #[cfg(unix)]
            Self::Std(child) => Ok((
                ChildStdin::from_std(child.stdin.take().ok_or_else(missing)?)?,
                ChildStdout::from_std(child.stdout.take().ok_or_else(missing)?)?,
            )),
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        match self {
            Self::Tokio(child) => child.start_kill(),
            #[cfg(unix)]
            Self::Std(child) => child.kill(),
        }
    }

    async fn wait(&mut self) -> io::Result<ExitStatus> {
        match self {
            Self::Tokio(child) => child.wait().await,
            #[cfg(unix)]
            Self::Std(child) => child.wait(),
        }
    }
}

const SAVE_STREAM_EVERY: Duration = Duration::from_millis(500);
const SPAWN_FAILED: &str = "spawn_failed";
#[cfg(unix)]
const GROUP_EXIT: Duration = Duration::from_secs(10);
#[cfg(unix)]
const CHILD: &str = "child.json";

fn seal_spawn_failure(log: &mut Journal) -> io::Result<()> {
    log.append(&Record::Intent {
        epoch: 0,
        body: serde_json::json!({"kind": SPAWN_FAILED}),
    })?;
    log.append(&Record::Seal)?;
    Ok(())
}

fn names_protected(record: &Record, protected: &HashSet<uuid::Uuid>) -> bool {
    let raw = match record {
        Record::Accepted { action, .. } => &action.raw,
        Record::Inbound { raw, .. } => raw,
        _ => return false,
    };
    let Ok(frame) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return true;
    };
    ["params", "result"].iter().any(|key| {
        frame[*key].get("sessionId").is_some_and(|value| {
            value
                .as_str()
                .and_then(|id| uuid::Uuid::parse_str(id).ok())
                .is_none_or(|id| id.is_nil() || protected.contains(&id))
        })
    })
}

impl Relay {
    async fn fail_before_spawn(self, error: io::Error) -> io::Result<()> {
        self.state
            .with(|state| seal_spawn_failure(&mut state.log))
            .await?;
        Err(error)
    }

    fn released(dir: &Path, header: &Header, protected: &HashSet<uuid::Uuid>) -> io::Result<bool> {
        let mut prefix = Prefix::open(dir, header)?;
        let end = prefix.durable_end()?;
        let whole = fs::symlink_metadata(dir.join(LOG))?.len() == end;
        let mut named =
            protected.contains(&header.log_id) || protected.contains(&header.execution_nonce);
        let quiet = idle::inactive(prefix, end, false, true, |record| {
            named |= names_protected(record, protected);
        })?;
        Ok(whole && quiet && !named)
    }

    fn inactive(dir: &Path, header: &Header, require_no_prompt: bool) -> io::Result<bool> {
        idle::inspect_activity(
            dir,
            header,
            if require_no_prompt {
                idle::sealed_unadmitted
            } else {
                sealed_quiet
            },
        )
    }

    pub fn create(dir: &Path, header: Header) -> io::Result<Self> {
        let mut log = Journal::create(dir, &header)?;
        #[cfg(unix)]
        let (listener, pane) = match journal::bind(dir) {
            Ok(listener) => listener,
            Err(error) => {
                seal_spawn_failure(&mut log)?;
                return Err(error);
            }
        };
        let (notify, progress) = watch::channel(Progress {
            end: log.end(),
            exited: false,
            retiring: false,
            cancel_at: None,
            setup_at: None,
        });
        let state = State {
            on_tool_result: |_, _| {},
            header: header.clone(),
            runtime_root: dir.ancestors().nth(3).unwrap_or(dir).to_path_buf(),
            workspace: PathBuf::new(),
            log,
            seat: watch::channel(0).0,
            steering: false,
            progress: notify,
            causes: HashSet::new(),
            accepted: HashSet::new(),
            upload_reads: HashMap::new(),
            streaming: None,
            stdout_closed: false,
            input_failed: false,
            prompts: cancel::Prompts::default(),
            idle: idle::Activity::new(std::time::Instant::now()),
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            #[cfg(unix)]
            listener,
            #[cfg(unix)]
            _pane: pane,
            header,
            state: Shared(Arc::new(Mutex::new(state))),
            progress,
        })
    }

    pub(crate) fn observing(
        self,
        on_tool_result: ToolResultObserver,
        workspace: &Path,
    ) -> io::Result<Self> {
        let mut state = self
            .state
            .0
            .lock()
            .map_err(|_| invalid("relay state held"))?;
        state.on_tool_result = on_tool_result;
        state.workspace = workspace.to_path_buf();
        drop(state);
        Ok(self)
    }

    pub async fn run(self, child: Child) -> io::Result<()> {
        self.run_child(RelayChild::Tokio(child)).await
    }

    #[cfg(unix)]
    pub(super) async fn run_reaping(self, child: ReapingChild) -> io::Result<()> {
        self.run_child(RelayChild::Std(child)).await
    }

    async fn run_child(self, mut child: RelayChild) -> io::Result<()> {
        #[cfg(unix)]
        let listener = Listener::from_std(self.listener);
        #[cfg(windows)]
        let listener = Listener::bind(&self.dir);
        let (mut listener, mut stdin, mut stdout) = match listener.and_then(|listener| {
            child
                .pipes()
                .map(|(stdin, stdout)| (listener, stdin, stdout))
        }) {
            Ok(pipes) => pipes,
            Err(error) => {
                let (closed, eof) = tokio::sync::oneshot::channel();
                drop(closed);
                let exit = reap(&mut child, eof, &self.state, self.progress.clone()).await?;
                record_exit(&self.state, exit).await?;
                return Err(error);
            }
        };
        let (stdout_closed, stdout_eof) = tokio::sync::oneshot::channel();
        let wait = async {
            let result = reap(&mut child, stdout_eof, &self.state, self.progress.clone()).await;
            self.state
                .with(|s| {
                    s.progress.send_modify(|p| p.exited = true);
                    Ok(())
                })
                .await?;
            result
        };
        let output = self.state.hold_on_error(async {
            capture(&mut stdout, &self.state, self.progress.clone()).await?;
            let _ = stdout_closed.send(());
            Ok(())
        });
        let lifetime = async {
            let (exit, output, input) = tokio::join!(
                wait,
                output,
                self.state.hold_on_error(pump(
                    &self.dir,
                    &self.header,
                    &mut stdin,
                    &self.state,
                    self.progress.clone()
                )),
            );
            let exit = exit?;
            output?;
            input?;
            record_exit(&self.state, exit).await
        };
        tokio::pin!(lifetime);
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                result = &mut lifetime => return result,
                Some(_) = clients.join_next() => {},
                socket = accept_connection(&mut listener), if clients.len() < 16 => {
                    clients.spawn(transport::serve(socket, self.state.clone()));
                }
            }
        }
    }
}

async fn wait_retirement(
    shared: &Shared,
    mut progress: watch::Receiver<Progress>,
) -> io::Result<()> {
    loop {
        let frontier = *progress.borrow_and_update();
        if frontier.retiring {
            return Ok(());
        }
        let deadline = frontier
            .cancel_at
            .map(|(_, at)| at)
            .into_iter()
            .chain(frontier.setup_at.map(|setup| setup.at))
            .min();
        if let Some(deadline) = deadline {
            tokio::select! {
                biased;
                _ = sleep_until(deadline) => {
                    shared.with(move |state| {
                        let now = Instant::now();
                        let epoch = *state.seat.borrow();
                        state.progress.send_if_modified(|current| {
                            let cancel_due = current.cancel_at == frontier.cancel_at
                                && current.cancel_at.is_some_and(|(_, at)| at <= now);
                            let setup_due = current.setup_at == frontier.setup_at
                                && current.setup_at.is_some_and(|setup| setup.epoch == epoch && setup.at <= now);
                            if !cancel_due && !setup_due {
                                return false;
                            }
                            current.retiring = true;
                            true
                        });
                        Ok(())
                    }).await?;
                    continue;
                }
                changed = progress.changed() => changed,
            }
        } else {
            progress.changed().await
        }.map_err(|_| invalid("relay retirement watch closed"))?;
    }
}

#[cfg(unix)]
async fn await_exit(
    child: &UnreapedChild,
    signal: &mut tokio::signal::unix::Signal,
) -> io::Result<()> {
    while !child.exited()? {
        signal
            .recv()
            .await
            .ok_or_else(|| invalid("relay child exit watch closed"))?;
    }
    Ok(())
}

#[cfg(windows)]
async fn reap(
    child: &mut RelayChild,
    stdout_eof: tokio::sync::oneshot::Receiver<()>,
    shared: &Shared,
    progress: watch::Receiver<Progress>,
) -> io::Result<(ExitStatus, bool)> {
    let drain = tokio::select! {
        biased;
        result = child.wait() => return Ok((result?, true)),
        result = wait_retirement(shared, progress) => { result?; false }
        closed = stdout_eof => closed.is_ok(),
    };
    if drain {
        shared
            .with(|s| {
                s.stdout_closed = true;
                Ok(())
            })
            .await?;
        if let Ok(status) = timeout(Duration::from_millis(200), child.wait()).await {
            return Ok((status?, true));
        }
    }
    child.kill()?;
    Ok((child.wait().await?, true))
}

#[cfg(unix)]
async fn reap(
    child: &mut RelayChild,
    stdout_eof: tokio::sync::oneshot::Receiver<()>,
    shared: &Shared,
    progress: watch::Receiver<Progress>,
) -> io::Result<(ExitStatus, bool)> {
    use tokio::signal::unix::{SignalKind, signal};
    let group = UnreapedChild::new(child.pid()?, matches!(child, RelayChild::Std(_)));
    let mut child_exit = signal(SignalKind::child())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let (ended, drain) = tokio::select! {
        biased;
        result = await_exit(&group, &mut child_exit) => { result?; (true, false) }
        result = wait_retirement(shared, progress) => { result?; (false, false) }
        _ = hangup.recv() => (false, false),
        _ = terminate.recv() => (false, false),
        closed = stdout_eof => (false, closed.is_ok()),
    };
    let grace = shared
        .with(move |s| {
            if drain {
                s.stdout_closed = true;
            } else {
                s.progress.send_modify(|p| p.retiring = true);
            }
            Ok(s.idle.dialect().exit_grace())
        })
        .await?;
    let deadline = Instant::now() + grace;
    let signalled = !ended && !group.exited()? && group.signal_group(false)?;
    if !ended {
        match tokio::time::timeout_at(deadline, await_exit(&group, &mut child_exit)).await {
            Ok(result) => result?,
            Err(_) => {
                if !group.exited()? {
                    child.kill()?;
                }
                await_exit(&group, &mut child_exit).await?;
            }
        }
    }
    let status = child.wait().await?;
    let remaining = if signalled {
        group.has_orphans()?
    } else {
        group.signal_orphans(false)?
    };
    if remaining {
        sleep_until(deadline).await;
        group.signal_orphans(true)?;
    }
    Ok((status, vanished(|| group.has_orphans()).await?))
}

#[cfg(unix)]
async fn vanished(mut alive: impl FnMut() -> io::Result<bool>) -> io::Result<bool> {
    let deadline = Instant::now() + GROUP_EXIT;
    while alive()? {
        if Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(true)
}

async fn record_exit(shared: &Shared, (status, gone): (ExitStatus, bool)) -> io::Result<()> {
    shared
        .append(Record::Exit {
            code: status.code(),
            #[cfg(unix)]
            signal: status.signal(),
            #[cfg(windows)]
            signal: None,
        })
        .await?;
    if !gone {
        return Err(invalid("relay process group outlived its kill"));
    }
    #[cfg(unix)]
    {
        use super::dialect::Dialect;
        use crate::services::process::tree::end_orphaned_tools;
        let spoken = |s: &mut State| Ok((s.idle.dialect(), s.header.destination));
        if let (Dialect::Claude, channel) = shared.with(spoken).await? {
            tokio::task::spawn_blocking(move || end_orphaned_tools(channel, None)).await??;
        }
    }
    shared.append(Record::Seal).await.map(drop)
}

async fn accept_connection(listener: &mut Listener) -> transport::Server {
    loop {
        #[cfg(unix)]
        let result = listener.accept().await.map(|(socket, _)| socket);
        #[cfg(windows)]
        let result = listener.accept().await;
        match result {
            Ok(socket) => return socket,
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
}

async fn capture(
    stdout: &mut ChildStdout,
    shared: &Shared,
    mut progress: watch::Receiver<Progress>,
) -> io::Result<()> {
    let mut source = BufReader::with_capacity(64 * 1024, stdout);
    let mut save_at = None;
    loop {
        let mut raw = Vec::new();
        let size = {
            let read = source.read_until(b'\n', &mut raw);
            tokio::pin!(read);
            loop {
                let due = save_at.unwrap_or_else(Instant::now);
                tokio::select! {
                    biased;
                    () = sleep_until(due), if save_at.is_some() => {
                        shared.with(|state| state.log.save()).await?;
                        save_at = None;
                    }
                    size = &mut read => break size?,
                    ended = async { progress.wait_for(|p| p.exited).await.map(drop) } => {
                        ended.map_err(|_| invalid("relay progress ended during capture"))?;
                        break timeout(EXIT_DRAIN, &mut read).await
                            .map_err(|_| invalid("relay stdout did not drain after child exit"))??;
                    }
                }
            }
        };
        if size == 0 {
            return shared.with(|state| state.log.save()).await;
        }
        let mut lines = vec![raw];
        while let Some(end) = source.buffer().iter().position(|byte| *byte == b'\n') {
            lines.push(source.buffer()[..=end].to_vec());
            source.consume(end + 1);
        }
        let unsaved = shared.with(move |state| state.receive(lines)).await?;
        save_at = unsaved.then(|| save_at.unwrap_or_else(|| Instant::now() + SAVE_STREAM_EVERY));
    }
}

async fn pump(
    dir: &Path,
    header: &Header,
    stdin: &mut (impl tokio::io::AsyncWrite + Unpin),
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
        let (next, pending) = tokio::task::spawn_blocking(move || -> io::Result<_> {
            while let Some(entry) = reader.next_until(frontier.end)? {
                if let Record::Accepted { action, .. } = entry.record {
                    return Ok((reader, Some((entry.span.start, action))));
                }
            }
            Ok((reader, None))
        })
        .await??;
        reader = next;
        if let Some((accepted_start, action)) = pending {
            let raw = &action.raw;
            let mut sent = 0;
            let attempted = writable;
            if writable {
                writable = tokio::select! {
                    biased;
                    _ = progress.wait_for(|p| p.retiring || p.exited) => false,
                    res = async {
                        while sent < raw.len() {
                            sent += match stdin.write(&raw[sent..]).await? {
                                0 => return Err(io::ErrorKind::WriteZero.into()),
                                written => written,
                            };
                        }
                        stdin.flush().await
                    } => res.is_ok(),
                };
            }
            let (complete, unsent) = (writable, sent == 0);
            let retry = attempted && unsent && action.is_choice() && !progress.borrow().exited;
            shared
                .with(move |s| {
                    s.append(Record::WriteResult {
                        accepted_start,
                        complete,
                        unsent,
                    })?;
                    if retry {
                        s.accepted.remove(action.dedup_key());
                    } else {
                        s.input_failed |= !complete;
                    }
                    Ok(())
                })
                .await?;
            writable |= retry;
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

#[cfg(any(test, feature = "test-support"))]
pub mod steering_tests {
    use super::super::recorded_steering::SteeringSeat;
    use super::{Controller, Header, Path, Record, Span, journal, output};
    use crate::services::tui_o::store::agy_delivery::TurnKey;

    pub fn fixture_log_observed(
        dir: &Path,
        header: &Header,
        write: impl FnOnce(&mut dyn FnMut(Record, Option<i64>) -> Span),
    ) {
        let mut log = journal::Journal::create(dir, header).unwrap();
        write(&mut |record, observed_ms| log.append_at(&record, observed_ms).unwrap());
    }

    pub fn enable() -> impl Drop {
        use super::super::boot_switch::ENABLED;
        use std::sync::atomic::Ordering::Relaxed;

        struct Restore(bool);
        impl Drop for Restore {
            fn drop(&mut self) {
                ENABLED.store(self.0, Relaxed);
            }
        }
        crate::config::test_env_lock::assert_shared_test_env_lock_held();
        Restore(ENABLED.swap(true, Relaxed))
    }

    pub fn controller_released(relay: &super::Relay) -> impl Future<Output = ()> + use<> {
        let seat = relay.state.0.lock().unwrap().seat.clone();
        async move { seat.closed().await }
    }

    pub async fn seat(
        controller: &mut Controller,
        dir: &Path,
        header: &Header,
        key: TurnKey,
        gateway: u64,
    ) -> impl Drop + use<> {
        let mut end = controller.frontier().await.unwrap();
        let dialect = loop {
            if let Some(prompt) = output::recorded_prompt(dir, header, key).unwrap() {
                break prompt.output.dialect;
            }
            end = controller.after(end).await.unwrap();
        };
        let epoch = controller.steering_epoch().unwrap();
        SteeringSeat::register(dir, header, key, epoch, (dialect, None, gateway), None)
    }

    pub fn assert_steered(dir: &Path, header: &Header, key: TurnKey, message: u64) {
        let prompt = output::recorded_prompt(dir, header, key).unwrap().unwrap();
        assert!(prompt.steered.contains(&message));
    }
}

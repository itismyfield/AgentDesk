use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use adk_test_support::test_support::wait::{WAIT_CAP, join_within};
use serde_json::{Value, json};

pub(super) const PANE: &str = "w1-1";
/// The root pane a launch through this server creates.
pub const LAUNCHED_PANE: &str = "w2-1";
pub(super) const SHELL: u32 = 10;
pub(super) const PROVIDER: u32 = 20;
const CHILD: u32 = 30;
pub const SINGLE_PANE_TERMINATION: &str = "pane.close";

/// One accepted connection: the request it carried and any bytes written after the reply.
#[derive(Debug, Clone, Default)]
pub(super) struct Seen {
    pub(super) request: Option<Value>,
    pub(super) after_reply: usize,
}

pub struct Server {
    pub(super) path: PathBuf,
    conns: Arc<Mutex<BTreeMap<usize, Seen>>>,
    stop: Arc<AtomicBool>,
    #[cfg(any(test, feature = "test-support"))]
    pub version: Arc<Mutex<String>>,
    pub(super) close_reply: Scripted,
    pub(super) process_info: Scripted,
    pub(super) placed_workspace: Arc<Mutex<Option<PlacedWorkspace>>>,
    pub(super) gone: Arc<AtomicBool>,
    /// How many next `pane.process_info` requests get no reply until the caller hangs up.
    #[cfg(any(test, feature = "test-support"))]
    pub withheld: Arc<AtomicUsize>,
    /// Once set, a close removes the pane from every later snapshot, as a last-pane close does.
    pub(super) vanish_on_close: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

fn socket_path() -> PathBuf {
    static SOCKETS: AtomicU64 = AtomicU64::new(0);
    let n = SOCKETS.fetch_add(1, Ordering::SeqCst);
    PathBuf::from("/tmp").join(format!("adk-hg-{}-{n}.sock", std::process::id()))
}

/// A whole reply that takes the default one's place for its request.
type Scripted = Arc<Mutex<Option<Value>>>;

pub(super) struct PlacedWorkspace {
    pub(super) label: String,
    pub(super) token: Option<String>,
    pub(super) child_with_parent: Option<bool>,
}

/// Answers by method, one request per connection, like Herdr.
pub(super) fn serve() -> Server {
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let conns = Arc::new(Mutex::new(BTreeMap::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let version = Arc::new(Mutex::new("0.9.3".into()));
    let (close_reply, process_info) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
    let vanish_on_close = Arc::new(AtomicBool::new(false));
    let gone = Arc::new(AtomicBool::new(false));
    let placed_workspace = Arc::new(Mutex::new(None));
    let withheld = Arc::new(AtomicUsize::new(0));
    let (state, stopped, withhold) = (conns.clone(), stop.clone(), withheld.clone());
    let (hello_version, closed) = (version.clone(), (close_reply.clone(), process_info.clone()));
    let vanish = vanish_on_close.clone();
    let (pane_gone, workspace) = (gone.clone(), placed_workspace.clone());
    let thread = thread::spawn(move || {
        let mut handlers = Vec::new();
        let mut index = 0;
        while !stopped.load(Ordering::SeqCst) {
            let Ok((stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(2));
                continue;
            };
            state.lock().unwrap().insert(index, Seen::default());
            let state = state.clone();
            let (version, close_reply) = (hello_version.clone(), closed.clone());
            let pane = (vanish.clone(), pane_gone.clone(), withhold.clone());
            let workspace = workspace.clone();
            handlers.push(thread::spawn(move || {
                answer(
                    stream,
                    index,
                    &state,
                    &version,
                    &close_reply,
                    &pane,
                    &workspace,
                )
            }));
            index += 1;
        }
        for handler in handlers {
            join_for_cleanup(handler);
        }
    });
    Server {
        path,
        conns,
        stop,
        #[cfg(any(test, feature = "test-support"))]
        version,
        close_reply,
        process_info,
        placed_workspace,
        gone,
        #[cfg(any(test, feature = "test-support"))]
        withheld,
        vanish_on_close,
        thread: Some(thread),
    }
}

/// `scripted` is set only for the request its slot answers.
fn reply(
    request: &Value,
    version: &str,
    scripted: Option<Value>,
    gone: bool,
    workspace: Option<&PlacedWorkspace>,
) -> Value {
    if let Some(mut reply) = scripted {
        reply["id"] = request["id"].clone();
        return reply;
    }
    let mut panes = Vec::new();
    let mut workspaces = Vec::new();
    if !gone {
        panes.push(
            json!({"pane_id": PANE, "terminal_id": "t1", "workspace_id": "w1",
            "tab_id": "w1:1", "focused": false, "agent_status": "idle", "revision": 7}),
        );
    }
    let mut tabs = Vec::new();
    if let Some(child) = workspace.filter(|ws| ws.child_with_parent.is_some()) {
        if !gone {
            tabs.push(
                json!({"workspace_id":"w1","tab_id":"w1:1","label":child.label,"pane_count":1}),
            );
        }
        if child.child_with_parent == Some(true) {
            for other in ["parent", "sibling"] {
                let pane = format!("w1-{other}");
                let tab = format!("w1:{other}");
                tabs.push(json!({"workspace_id":"w1","tab_id":tab,"label":other,"pane_count":1}));
                panes.push(json!({"pane_id":pane,"workspace_id":"w1","tab_id":tab,"revision":7}));
            }
        }
        if !tabs.is_empty() {
            workspaces.push(json!({"workspace_id":"w1","label":"parent","pane_count":panes.len(),"tab_count":tabs.len()}));
        }
    } else if let Some(workspace) = workspace {
        if !gone {
            workspaces.push(json!({
                "workspace_id": "w1", "label": workspace.label, "pane_count": 1, "tab_count": 1,
                "tokens": {"adk_launch": workspace.token}
            }));
        }
        if workspace.token.is_some() {
            // A last-pane close removes w1 only. The other launch keeps the same display name.
            workspaces.push(json!({
                "workspace_id": "other", "label": workspace.label, "pane_count": 1, "tab_count": 1,
                "tokens": {"adk_launch": "11111111111111111111111111111111"}
            }));
            panes.push(
                json!({"pane_id": "other-1", "terminal_id": "t-other", "workspace_id": "other",
                "tab_id": "other:1", "focused": false, "agent_status": "idle", "revision": 7}),
            );
        }
    }
    let result = match request["method"].as_str().unwrap_or("") {
        "ping" => json!({"type": "pong", "version": version, "protocol": 22}),
        "pane.process_info" => json!({"type": "pane_process_info", "process_info": {
            "pane_id": PANE, "shell_pid": SHELL, "foreground_process_group_id": PROVIDER,
            "foreground_processes": [{"pid": PROVIDER, "name": "claude"}, {"pid": CHILD, "name": "node"}]
        }}),
        "pane.read" if !gone && request["params"]["pane_id"] == PANE => {
            json!({"type": "pane_read", "read": {
                "pane_id": PANE, "source": request["params"]["source"],
                "text": include_str!("../../../../tests/fixtures/tui_input/claude-2.1.293-idle.txt"),
                "revision": 7, "truncated": false
            }})
        }
        "session.snapshot" => json!({"type": "session_snapshot", "snapshot": {
            "version": "0.9.3", "protocol": 22, "workspaces": workspaces, "tabs": tabs, "layouts": [],
            "agents": [], "panes": panes
        }}),
        // A launch's root pane opens where it was asked to.
        "workspace.create" => json!({"type": "workspace_created", "root_pane": {
            "pane_id": LAUNCHED_PANE, "workspace_id": "w2", "tab_id": "w2:1", "revision": 0,
            "cwd": request["params"]["cwd"]
        }}),
        "workspace.rename" => json!({"type": "workspace_info", "workspace": {
            "workspace_id": request["params"]["workspace_id"], "label": request["params"]["label"],
            "pane_count": 1, "tab_count": 1
        }}),
        _ => json!({"type": "ok"}),
    };
    json!({"id": request["id"], "result": result})
}

fn answer(
    stream: UnixStream,
    index: usize,
    conns: &Mutex<BTreeMap<usize, Seen>>,
    version: &Mutex<String>,
    (close_reply, process_info): &(Scripted, Scripted),
    (vanish_on_close, gone, withheld): &(Arc<AtomicBool>, Arc<AtomicBool>, Arc<AtomicUsize>),
    workspace: &Mutex<Option<PlacedWorkspace>>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let request: Option<Value> = serde_json::from_str(&line).ok();
    conns.lock().unwrap().get_mut(&index).unwrap().request = request.clone();
    let take = |n: usize| n.checked_sub(1);
    let info = |r: &Value| r["method"] == "pane.process_info";
    if request.as_ref().is_some_and(info)
        && withheld
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, take)
            .is_ok()
    {
        let _ = reader.read_to_end(&mut Vec::new());
        return;
    }
    if let Some(request) = request {
        let close = request["method"] == SINGLE_PANE_TERMINATION;
        let close_reply = close_reply.lock().unwrap().clone().filter(|_| close);
        let info = process_info.lock().unwrap().clone();
        let info = info.filter(|_| request["method"] == "pane.process_info");
        let reply = reply(
            &request,
            &version.lock().unwrap(),
            close_reply.or(info),
            gone.load(Ordering::SeqCst),
            workspace.lock().unwrap().as_ref(),
        );
        if close && vanish_on_close.load(Ordering::SeqCst) {
            gone.store(true, Ordering::SeqCst);
        }
        let _ = writer.write_all(format!("{reply}\n").as_bytes());
    }
    // One reply, then Herdr's side is closed; later bytes are only counted.
    let _ = writer.shutdown(Shutdown::Write);
    let mut rest = Vec::new();
    let _ = reader.read_to_end(&mut rest);
    conns.lock().unwrap().get_mut(&index).unwrap().after_reply = rest.len();
}

impl Server {
    pub(super) fn mutations(&self) -> Vec<Value> {
        self.conns()
            .into_iter()
            .filter_map(|seen| seen.request)
            .filter(|r| {
                !matches!(
                    r["method"].as_str(),
                    Some("ping" | "session.snapshot" | "pane.process_info")
                )
            })
            .collect()
    }

    /// Every connection, once no new one has been accepted for a few polls: a refused write
    /// dials and hangs up, which the accept loop sees a moment later.
    pub(super) fn conns(&self) -> Vec<Seen> {
        let count = || self.conns.lock().unwrap().len();
        let mut seen = count();
        loop {
            thread::sleep(Duration::from_millis(30));
            let now = count();
            if now == seen {
                break;
            }
            seen = now;
        }
        self.conns.lock().unwrap().values().cloned().collect()
    }

    /// The writes that reached the pane, in order.
    #[cfg(any(test, feature = "test-support"))]
    pub fn sends(&self) -> Vec<Value> {
        let requests = self.conns().into_iter().filter_map(|seen| seen.request);
        requests
            .filter(|r| {
                r["method"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("pane.send"))
            })
            .map(|r| r["params"].clone())
            .collect()
    }
}

pub(super) fn join_for_cleanup(thread: JoinHandle<()>) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        join_within(thread, WAIT_CAP)
    }));
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            join_for_cleanup(thread);
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

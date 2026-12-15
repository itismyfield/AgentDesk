//! Real Unix-socket round trips against an in-process scripted server that, like Herdr,
//! answers the one request a connection carries and closes it.
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::thread::{self, JoinHandle};
use std::time::UNIX_EPOCH;

use serde_json::{Value, json};

use super::*;
use crate::services::session_host::herdr::model::ExecutionState;
use crate::services::session_host::herdr::provenance::StartIdentity;
use crate::services::session_host::herdr_host::HerdrHost;
use crate::services::session_host::model::{
    HostError, HostLiveness, HostMutation, HostPresence, HostSessionRef,
};
use crate::services::session_host::traits::InteractiveSessionHost;

const PANE: &str = "w1-1";

/// What the server does with the one request its connection carries.
#[derive(Clone)]
enum Turn {
    /// Answers with this result, echoing the request id.
    Result(Value),
    /// Answers with a schema error body.
    Remote(&'static str),
    /// Writes these bytes verbatim, whatever the request.
    Raw(String),
    /// Reads the request and closes without answering.
    Close,
    /// Reads the request, waits, then answers `ok`.
    Late(Duration),
    /// Never reads, so the client's writes back up.
    Stall(Duration),
    /// Reads the request, waits, notes whether another request was in flight, answers `ok`.
    Peek(Duration),
}

/// One accepted connection: the request it carried, if any, and every byte it sent.
#[derive(Debug, Clone, Default)]
struct Seen {
    request: Option<Value>,
    bytes: usize,
}

#[derive(Default)]
struct Shared {
    conns: Mutex<BTreeMap<usize, Seen>>,
    in_flight: AtomicUsize,
    overlaps: AtomicUsize,
}

struct Server {
    path: PathBuf,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

static SOCKETS: AtomicUsize = AtomicUsize::new(0);

fn socket_path() -> PathBuf {
    let dir = std::env::temp_dir();
    let dir = if dir.as_os_str().len() > 70 {
        PathBuf::from("/tmp")
    } else {
        dir
    };
    let n = SOCKETS.fetch_add(1, Ordering::SeqCst);
    dir.join(format!("adk-hd-{}-{n}.sock", std::process::id()))
}

/// Serves connection `n` with `turns[n]`, the last turn repeating, each on its own thread.
fn serve(turns: Vec<Turn>) -> Server {
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let shared = Arc::new(Shared::default());
    let stop = Arc::new(AtomicBool::new(false));
    let (state, stopped) = (shared.clone(), stop.clone());
    let thread = thread::spawn(move || {
        let mut handlers = Vec::new();
        let mut index = 0;
        while !stopped.load(Ordering::SeqCst) {
            let Ok((stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let turn = turns[index.min(turns.len() - 1)].clone();
            state.conns.lock().unwrap().insert(index, Seen::default());
            let state = state.clone();
            handlers.push(thread::spawn(move || run_conn(stream, index, turn, &state)));
            index += 1;
        }
        for handler in handlers {
            let _ = handler.join();
        }
    });
    Server {
        path,
        shared,
        stop,
        thread: Some(thread),
    }
}

fn run_conn(stream: UnixStream, index: usize, turn: Turn, shared: &Shared) {
    // Fails with EINVAL once the client has already hung up; the read then sees EOF.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    if let Turn::Stall(pause) = turn {
        thread::sleep(pause);
        return;
    }
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let request: Option<Value> = serde_json::from_str(&line).ok();
    let record = |extra: usize| {
        let mut conns = shared.conns.lock().unwrap();
        let seen = conns.entry(index).or_default();
        seen.request = request.clone();
        seen.bytes = line.len() + extra;
    };
    record(0);
    let Some(id) = request.as_ref().map(|request| request["id"].clone()) else {
        return;
    };
    let mut send = |body: Value| {
        let _ = writer.write_all(format!("{body}\n").as_bytes());
    };
    match turn {
        Turn::Result(result) => send(json!({"id": id, "result": result})),
        Turn::Remote(code) => {
            send(json!({"id": id, "error": {"code": code, "message": "no such pane"}}));
        }
        Turn::Raw(bytes) => {
            let _ = writer.write_all(bytes.as_bytes());
        }
        Turn::Close => return,
        Turn::Late(pause) => {
            thread::sleep(pause);
            send(json!({"id": id, "result": {"type": "ok"}}));
        }
        Turn::Peek(pause) => {
            shared.in_flight.fetch_add(1, Ordering::SeqCst);
            thread::sleep(pause);
            if shared.in_flight.load(Ordering::SeqCst) > 1 {
                shared.overlaps.fetch_add(1, Ordering::SeqCst);
            }
            shared.in_flight.fetch_sub(1, Ordering::SeqCst);
            send(json!({"id": id, "result": {"type": "ok"}}));
        }
        Turn::Stall(_) => unreachable!(),
    }
    // Like Herdr: one reply, then the server's side is closed; later bytes are only counted.
    let _ = writer.shutdown(Shutdown::Write);
    let mut rest = Vec::new();
    let _ = reader.read_to_end(&mut rest);
    record(rest.len());
}

impl Server {
    fn conns(&self) -> Vec<Seen> {
        self.shared
            .conns
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect()
    }

    /// Requests in accept order, with the connection that carried each.
    fn requests(&self) -> Vec<(usize, Value)> {
        let conns = self.conns().into_iter().enumerate();
        conns
            .filter_map(|(conn, seen)| seen.request.map(|request| (conn, request)))
            .collect()
    }

    fn methods(&self) -> Vec<String> {
        let requests = self.requests().into_iter();
        requests
            .map(|(_, request)| request["method"].as_str().unwrap_or("?").to_string())
            .collect()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn config() -> HerdrSocketConfig {
    HerdrSocketConfig {
        io_timeout: Duration::from_millis(300),
        read_deadline: Duration::from_millis(600),
        retry_backoff: Duration::from_millis(50),
        max_frame_bytes: MAX_FRAME_BYTES,
    }
}

fn endpoint(server: &Server) -> HerdrEndpoint {
    HerdrEndpoint::new("mac-mini", "pilot", &server.path, "adk").unwrap()
}

fn start(seconds: u64) -> ProcessStart {
    ProcessStart {
        identity: StartIdentity::Darwin { seconds, micros: 0 },
        wall_clock: UNIX_EPOCH + Duration::from_secs(seconds),
    }
}

type Peer = Result<(u32, ProcessStart), RestoreUnverified>;

/// The server each dial reaches, in dial order; the last one repeats.
fn peers(peers: Vec<Peer>) -> PeerReader {
    let peers = Mutex::new(peers);
    Box::new(move |_stream| {
        let mut peers = peers.lock().unwrap();
        if peers.len() > 1 {
            peers.remove(0)
        } else {
            peers[0]
        }
    })
}

const SEVEN: Peer = Ok((
    7,
    ProcessStart {
        identity: StartIdentity::Darwin {
            seconds: 1_000,
            micros: 0,
        },
        wall_clock: UNIX_EPOCH,
    },
));

fn witness(server: &Server, pid: u32, seconds: u64) -> ServerWitness {
    ServerWitness {
        socket: server.path.clone(),
        pid,
        start: start(seconds).identity,
    }
}

fn transport_with(
    server: &Server,
    config: HerdrSocketConfig,
    seen: Vec<Peer>,
) -> HerdrSocketTransport {
    HerdrSocketTransport::new(&endpoint(server), config, LineJsonFraming)
        .with_peer_reader(peers(seen))
}

fn host_with(
    server: &Server,
    config: HerdrSocketConfig,
    seen: Vec<Peer>,
) -> HerdrHost<HerdrSocketTransport> {
    HerdrHost::new(endpoint(server), transport_with(server, config, seen))
}

fn host(server: &Server, config: HerdrSocketConfig) -> HerdrHost<HerdrSocketTransport> {
    host_with(server, config, vec![SEVEN])
}

fn pane() -> HostSessionRef<'static> {
    HostSessionRef::herdr_pane(PANE)
}

fn process_info(pane_id: &str) -> Turn {
    Turn::Result(json!({"type": "pane_process_info", "process_info": {
        "pane_id": pane_id, "shell_pid": 4242, "foreground_process_group_id": 5151
    }}))
}

fn snapshot() -> Turn {
    Turn::Result(json!({"type": "session_snapshot", "snapshot": {
        "version": "0.9.1", "protocol": 22, "workspaces": [], "tabs": [], "layouts": [],
        "agents": [], "panes": [{
            "pane_id": PANE, "terminal_id": "t1", "workspace_id": "w1", "tab_id": "w1:1",
            "focused": false, "agent_status": "idle", "revision": 7
        }]
    }}))
}

fn ok() -> Turn {
    Turn::Result(json!({"type": "ok"}))
}

fn send(id: &str) -> HerdrCall {
    HerdrCall {
        id: id.into(),
        request: HerdrRequest::PaneSendText {
            pane_id: PANE.into(),
            text: "x".into(),
        },
    }
}

fn send_outcome(
    server: &Server,
    config: HerdrSocketConfig,
    call: &HerdrCall,
) -> Result<HostMutation, HostError> {
    let transport = transport_with(server, config, vec![SEVEN]);
    let outcome = transport.call_with_witness(call, &witness(server, 7, 1_000));
    super::super::contract::mutation_result(call, outcome, PANE)
}

fn indeterminate(outcome: Result<HostMutation, HostError>, why: &str) -> String {
    match outcome {
        Ok(HostMutation::Indeterminate(detail)) => detail,
        other => panic!("{why}: expected Indeterminate, got {other:?}"),
    }
}

#[test]
fn herdr_socket_round_trip_sends_each_schema_request_on_its_own_connection() {
    let server = serve(vec![process_info(PANE), ok()]);
    let herdr = host(&server, config());
    assert_eq!(herdr.execution_pid(pane()), Ok(Some(4242)));
    assert_eq!(
        send_outcome(&server, config(), &send("adk-2")),
        Ok(HostMutation::Confirmed)
    );
    assert_eq!(
        server.requests(),
        vec![
            (
                0,
                json!({"id": "adk-1", "method": "pane.process_info", "params": {"pane_id": PANE}})
            ),
            (
                1,
                json!({"id": "adk-2", "method": "pane.send_text",
                    "params": {"pane_id": PANE, "text": "x"}})
            ),
        ],
        "one request per connection and no ping in front of it"
    );
    thread::sleep(Duration::from_millis(100));
    assert!(
        server.conns().iter().all(|seen| seen.request.is_some()
            && seen.bytes == format!("{}\n", seen.request.as_ref().unwrap()).len()),
        "nothing pipelined after the request: {:?}",
        server.conns()
    );
}

#[test]
fn herdr_socket_unclear_replies_never_confirm_input_and_are_never_resent() {
    let small = HerdrSocketConfig {
        max_frame_bytes: 100,
        ..config()
    };
    let long = format!(
        "{{\"id\":\"adk-1\",\"result\":{{\"type\":\"ok\",\"pad\":\"{}\"}}}}\n",
        "x".repeat(200)
    );
    for (turn, reason) in [
        (Turn::Raw("{\"id\":\"adk-1\",".into()), "partial frame"),
        (Turn::Raw(long), "frame over 100 bytes"),
        (Turn::Raw("not json\n".into()), "malformed reply"),
        (Turn::Close, "closed before a reply"),
        (Turn::Late(Duration::from_millis(900)), "timed out"),
    ] {
        let server = serve(vec![turn]);
        let detail = indeterminate(send_outcome(&server, small, &send("adk-1")), reason);
        assert!(detail.contains(reason), "{reason}: {detail}");
        assert_eq!(server.methods(), ["pane.send_text"], "{reason}: no resend");
    }
}

#[test]
fn herdr_socket_reply_must_match_id_and_type() {
    let wrong_id = Turn::Raw("{\"id\":\"adk-9\",\"result\":{\"type\":\"ok\"}}\n".into());
    let server = serve(vec![wrong_id]);
    let why = "a reply for another id must not confirm input";
    let detail = indeterminate(send_outcome(&server, config(), &send("adk-1")), why);
    assert!(detail.contains("reply id adk-9"), "{detail}");
    let stale = Turn::Raw(
        "{\"id\":\"adk-7\",\"result\":{\"type\":\"pane_process_info\",\"process_info\":{\"pane_id\":\"w1-1\",\"shell_pid\":1}}}\n".into(),
    );
    let server = serve(vec![stale]);
    let herdr = host(&server, config());
    assert!(
        matches!(herdr.execution_pid(pane()), Err(HostError::Protocol(_))),
        "a reply for another id must not answer this call"
    );
    let server = serve(vec![snapshot()]);
    let why = "a reply of another type must not confirm input";
    let detail = indeterminate(send_outcome(&server, config(), &send("adk-1")), why);
    assert!(detail.contains("unexpected result"), "{why}: {detail}");
    let server = serve(vec![ok()]);
    let herdr = host(&server, config());
    assert!(matches!(
        herdr.execution_pid(pane()),
        Err(HostError::Protocol(_))
    ));
}

// Execution evidence joins a snapshot only when both connections named the same server.
#[test]
fn herdr_socket_observation_joins_only_replies_from_one_known_server() {
    let other_pid = Ok((8, start(1_000)));
    let restarted = Ok((7, start(1_001)));
    let unread = Err(RestoreUnverified::ProcessUnreadable);
    for (seen, joined) in [
        (vec![SEVEN, SEVEN], true),
        (vec![SEVEN, other_pid], false),
        (vec![SEVEN, restarted], false),
        (vec![SEVEN, unread], false),
        (vec![unread, SEVEN], false),
        (vec![unread, unread], false),
    ] {
        let server = serve(vec![snapshot(), process_info(PANE)]);
        let herdr = host_with(&server, config(), seen.clone());
        let observation = herdr.observe(pane());
        assert_eq!(observation.presence(), HostPresence::Present, "{seen:?}");
        let execution = (observation.execution, observation.shell_pid);
        if joined {
            assert_eq!(execution, (ExecutionState::Live, Some(4242)));
            assert_eq!(observation.liveness(), HostLiveness::Live);
        } else {
            assert_eq!(execution, (ExecutionState::Unknown, None), "{seen:?}");
            assert_eq!(observation.liveness(), HostLiveness::ProbeError, "{seen:?}");
        }
    }
}

/// Runs `between` right after a snapshot exchange returns, before the caller resumes.
struct PauseAfterSnapshot<'a> {
    inner: HerdrSocketTransport,
    between: &'a (dyn Fn() + Sync),
}

impl HerdrTransport for PauseAfterSnapshot<'_> {
    fn call(&self, call: &HerdrCall) -> (HerdrOutcome, Witnessed) {
        let exchange = self.inner.call(call);
        if call.request == (HerdrRequest::SessionSnapshot {}) {
            (self.between)();
        }
        exchange
    }

    fn call_with_witness(&self, call: &HerdrCall, expected: &ServerWitness) -> HerdrOutcome {
        self.inner.call_with_witness(call, expected)
    }
}

// A mutation is written only on a connection whose server is the verified one.
#[test]
fn herdr_socket_writes_a_mutation_only_to_the_verified_server() {
    let verified = |server: &Server| witness(server, 7, 1_000);
    let server = serve(vec![ok()]);
    let transport = transport_with(&server, config(), vec![SEVEN]);
    let outcome = transport.call_with_witness(&send("adk-1"), &verified(&server));
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(server.methods(), ["pane.send_text"]);

    for (reached, why) in [
        (Ok((8, start(1_000))), "another pid"),
        (Ok((7, start(1_001))), "the same pid started again"),
        (
            Err(RestoreUnverified::ProcessUnreadable),
            "an unreadable start",
        ),
        (Err(RestoreUnverified::NoPeer), "no peer pid"),
    ] {
        let server = serve(vec![ok()]);
        let transport = transport_with(&server, config(), vec![reached]);
        let outcome = transport.call_with_witness(&send("adk-1"), &verified(&server));
        assert!(
            matches!(outcome, Err(HerdrTransportError::NotSent(_))),
            "{why}: {outcome:?}"
        );
        thread::sleep(Duration::from_millis(50));
        let conns = server.conns();
        assert_eq!(conns.len(), 1, "{why}: dialled once");
        assert_eq!(conns[0].bytes, 0, "{why}: 0 bytes written");
    }

    let server = serve(vec![ok()]);
    let transport = transport_with(&server, config(), vec![SEVEN]);
    let mut elsewhere = verified(&server);
    elsewhere.socket = PathBuf::from("/tmp/another-endpoint.sock");
    let outcome = transport.call_with_witness(&send("adk-1"), &elsewhere);
    assert!(
        matches!(outcome, Err(HerdrTransportError::NotSent(_))),
        "{outcome:?}"
    );
    let (outcome, _) = transport.call(&send("adk-2"));
    assert!(
        matches!(outcome, Err(HerdrTransportError::NotSent(_))),
        "a mutation without a witness is refused: {outcome:?}"
    );
    thread::sleep(Duration::from_millis(50));
    assert!(server.conns().is_empty(), "neither dialled");
}

#[test]
fn guarded_close_hands_off_no_bytes_after_admission_is_lost() {
    use crate::services::session_host::herdr::contract::FrameWrite;

    let server = serve(vec![ok()]);
    let transport = transport_with(&server, config(), vec![SEVEN]);
    let verified = witness(&server, 7, 1_000);
    let close = HerdrCall {
        id: "adk-close".into(),
        request: HerdrRequest::PaneClose {
            pane_id: PANE.into(),
        },
    };
    let denied = HerdrTransportError::NotSent("superseded epoch".into());
    assert_eq!(
        transport.call_with_admission(
            &close,
            &verified,
            Some(&{
                let denied = denied.clone();
                move |_: FrameWrite<'_>| Err(denied.clone())
            })
        ),
        Err(denied)
    );
    let allowed = |write: FrameWrite<'_>| write();
    assert!(
        transport
            .call_with_admission(&close, &verified, Some(&allowed))
            .is_ok()
    );
    let observed = server.shared.clone();
    drop(server);
    let conns = observed.conns.lock().unwrap();
    assert_eq!(conns.len(), 2);
    assert_eq!(conns[&0].bytes, 0);
    assert_eq!(conns[&1].request.as_ref().unwrap()["method"], "pane.close");
}

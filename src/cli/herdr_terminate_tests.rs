//! `agentdesk herdr terminate` against loopback HTTP mocks: one POST to a checked loopback base
//! with no redirect, no database and no retry, and exit 0 only for the server's 200 `retired`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use clap::Parser;
use serde_json::{Value, json};

use super::{HerdrArgs, HerdrCommand, run};
use crate::cli::client::{LOCAL_POST_READ, LocalPostError, post_json_local_at, post_local};
use crate::config::TestEnvVarGuard;
use crate::config::test_env_lock::acquire_shared_test_env_lock;
use crate::services::discord::test_fixtures::discord_http::is_port_discovery_probe;
use crate::test_support::wait::join_within;

const PATH: &str = "/api/herdr/terminate";

/// One request a mock received.
#[derive(Debug, Clone)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    body: String,
}

#[derive(Clone)]
enum Reply {
    Json(u16, Value),
    Redirect(u16, String),
}

struct Mock {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
    reply: Arc<Mutex<Reply>>,
    stop: Arc<AtomicBool>,
}

impl Mock {
    fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mock = Self {
            addr: listener.local_addr().unwrap(),
            seen: Arc::default(),
            reply: Arc::new(Mutex::new(reply)),
            stop: Arc::default(),
        };
        let (seen, reply, stop) = (mock.seen.clone(), mock.reply.clone(), mock.stop.clone());
        thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let reply = reply.lock().unwrap().clone();
                answer(stream, &seen, reply);
            }
        });
        mock
    }

    fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn set(&self, reply: Reply) {
        *self.reply.lock().unwrap() = reply;
    }

    fn take_post(&self) -> Seen {
        let requests = std::mem::take(&mut *self.seen.lock().unwrap());
        one_post(requests)
    }
}

fn one_post(requests: Vec<Seen>) -> Seen {
    let [request]: [Seen; 1] = requests
        .try_into()
        .expect("one terminate POST without retry");
    assert_eq!(request.line, format!("POST {PATH} HTTP/1.1"));
    assert_eq!(
        serde_json::from_str::<Value>(&request.body).unwrap(),
        body()
    );
    request
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn read_request(mut stream: &TcpStream) -> Option<Seen> {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let _ = reader.read_line(&mut line);
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap_or((header.as_str(), ""));
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    let header = |key: &str| {
        headers
            .iter()
            .find_map(|(n, v)| (n == key).then_some(v.as_str()))
    };
    let length = header("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let mut parts = line.split_ascii_whitespace();
    if is_port_discovery_probe(
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        header("authorization").is_some(),
        header("user-agent").map(str::as_bytes),
    ) {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return None;
    }
    let body = String::from_utf8_lossy(&body).into_owned();
    Some(Seen {
        line: line.trim().to_string(),
        headers,
        body,
    })
}

fn answer(mut stream: TcpStream, seen: &Mutex<Vec<Seen>>, reply: Reply) {
    let Some(request) = read_request(&stream) else {
        return;
    };
    seen.lock().unwrap().push(request);
    let (status, extra, payload) = match reply {
        Reply::Json(status, value) => (status, String::new(), value.to_string()),
        Reply::Redirect(status, location) => {
            (status, format!("location: {location}\r\n"), String::new())
        }
    };
    let response = format!(
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

struct Env {
    _config: TestEnvVarGuard,
    _root: tempfile::TempDir,
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

fn env(token: Option<&str>) -> Env {
    let lock = acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("config").join("agentdesk.yaml");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let token = token.map_or(String::new(), |token| {
        format!("  auth_token: \"{token}\"\n")
    });
    let yaml = format!(
        "server:\n  port: 1\n{token}database:\n  enabled: true\n  host: 127.0.0.1\n  port: 1\n"
    );
    std::fs::write(&path, yaml).unwrap();
    Env {
        _config: TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &path),
        _root: root,
        _lock: lock,
    }
}

fn api(base: &str) -> TestEnvVarGuard {
    TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_API_URL",
        std::ffi::OsStr::new(base),
    )
}

fn body() -> Value {
    json!({"session_key": "claude/h/mac-mini:AgentDesk-claude-act", "execution_nonce": "n", "reason": "r"})
}

fn cli() -> Result<(), String> {
    run(HerdrArgs {
        command: HerdrCommand::Terminate {
            session_key: "claude/h/mac-mini:AgentDesk-claude-act".into(),
            execution_nonce: "n".into(),
            reason: "r".into(),
            verify_by_pane: false,
        },
    })
}

fn drain_requests(target: &TcpListener) -> Vec<Seen> {
    target.set_nonblocking(true).unwrap();
    let mut requests = Vec::new();
    loop {
        match target.accept() {
            Ok((stream, _)) => requests.extend(read_request(&stream)),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return requests,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => panic!("accept: {e}"),
        }
    }
}

// A non-loopback base, or a name that merely looks loopback, is refused before any dial; the
// CLI takes the same path from `AGENTDESK_API_URL`.
#[test]
fn act_cli_terminate_refuses_remote_api_url() {
    let _env = env(None);
    let _api = api("http://100.64.0.5:8791");
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = target.local_addr().unwrap().port();
    for base in [
        "http://100.64.0.5:9".to_string(),
        format!("http://127.0.0.1.nip.io:{port}"),
        format!("http://[::ffff:127.0.0.1]:{port}"),
    ] {
        assert_eq!(
            post_json_local_at(&base, PATH, &body()),
            Err(LocalPostError::NotLoopback),
            "{base}"
        );
    }
    let refused = cli().unwrap_err();
    assert!(refused.contains("NotLoopback"), "{refused}");
    assert!(drain_requests(&target).is_empty());
}

// The CLI sends one POST with the three fields, the configured Bearer and no Origin, and never
// touches the database; only a 200 whose result is `retired` exits 0.
#[test]
fn act_cli_terminate_never_opens_postgres() {
    for token in [Some("tok-cl2"), None] {
        let _env = env(token);
        let mock = Mock::start(Reply::Json(200, json!({"result": "retired"})));
        let _api = api(&mock.base());
        assert_eq!(cli(), Ok(()), "token {token:?}");
        let seen = mock.take_post();
        let header = |name: &str| {
            let found = seen.headers.iter().filter(|(n, _)| n == name);
            found.map(|(_, value)| value.clone()).collect::<Vec<_>>()
        };
        let bearer = token.map(|token| format!("Bearer {token}"));
        assert_eq!(
            header("authorization"),
            bearer.into_iter().collect::<Vec<_>>()
        );
        assert!(header("origin").is_empty());
    }
    let _env = env(None);
    let mock = Mock::start(Reply::Json(500, json!({})));
    let _api = api(&mock.base());
    for (status, result) in [(500, "retired"), (409, "retired"), (200, "refused")] {
        mock.set(Reply::Json(status, json!({"result": result})));
        assert!(cli().is_err(), "HTTP {status} {result} is not success");
        mock.take_post();
    }
}

#[derive(Parser)]
struct Command {
    #[command(subcommand)]
    command: HerdrCommand,
}

#[test]
fn act_cli_terminate_requires_all_fields() {
    let all = [
        "--session-key",
        "k",
        "--execution-nonce",
        "n",
        "--reason",
        "r",
    ];
    let parse = |skip: Option<usize>| {
        let args = all
            .chunks(2)
            .enumerate()
            .filter(|(at, _)| Some(*at) != skip);
        let args = args.flat_map(|(_, pair)| pair.iter().copied());
        Command::try_parse_from(["herdr", "terminate"].into_iter().chain(args))
    };
    assert!(matches!(
        parse(None).map(|parsed| parsed.command),
        Ok(HerdrCommand::Terminate { .. })
    ));
    for missing in 0..3 {
        assert!(parse(Some(missing)).is_err(), "argument {missing} missing");
    }
}

// Every redirect status is a failure answered by the first server only; its target is never
// dialled, directly or through the CLI.
#[test]
fn act_cli_terminate_never_follows_redirect() {
    let _env = env(None);
    let target = TcpListener::bind("127.0.0.1:0").unwrap();
    let location = format!("http://{}{PATH}", target.local_addr().unwrap());
    let first = Mock::start(Reply::Json(500, json!({})));
    let _api = api(&first.base());
    for status in [301, 302, 303, 307, 308] {
        first.set(Reply::Redirect(status, location.clone()));
        assert_eq!(
            post_json_local_at(&first.base(), PATH, &body()),
            Err(LocalPostError::Redirect(status))
        );
        first.take_post();
        let failed = cli().unwrap_err();
        assert!(failed.contains(&format!("Redirect({status})")), "{failed}");
        first.take_post();
    }
    assert!(drain_requests(&target).is_empty());
}

// A server that stops answering ends the wait with an error, and the request is never resent.
// The CLI waits that long for the answer, measured here with a short wait on the same path.
#[test]
fn act_cli_terminate_stalled_server_times_out_once() {
    assert_eq!(LOCAL_POST_READ, Duration::from_secs(120));
    let _env = env(None);
    let _api = TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_API_URL");
    let stalled = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", stalled.local_addr().unwrap());
    let client =
        thread::spawn(move || post_local(&base, PATH, &body(), Duration::from_millis(300)));
    let result = join_within(client, Duration::from_secs(10));
    assert!(
        matches!(result, Err(LocalPostError::Transport(_))),
        "{result:?}"
    );
    one_post(drain_requests(&stalled));
}

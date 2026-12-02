//! `agentdesk herdr terminate` against loopback HTTP mocks: one POST to a checked loopback base
//! with no redirect, no database and no retry, and exit 0 only for the server's 200 `retired`.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use super::{HerdrArgs, HerdrCommand, run};
use crate::cli::client::{LocalPostError, post_json_local_at};
use crate::config::TestEnvVarGuard;
use crate::config::test_env_lock::acquire_shared_test_env_lock;

const PATH: &str = "/api/herdr/terminate";

#[derive(Clone)]
enum Reply {
    Json(u16, Value),
    Redirect(u16, String),
}

/// A loopback HTTP server that records every connection and answers each with `reply`.
struct Mock {
    addr: SocketAddr,
    connections: Arc<AtomicUsize>,
    /// The request line of every request received.
    seen: Arc<Mutex<Vec<String>>>,
    reply: Arc<Mutex<Reply>>,
    stop: Arc<AtomicBool>,
}

impl Mock {
    fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mock = Self {
            addr: listener.local_addr().unwrap(),
            connections: Arc::default(),
            seen: Arc::default(),
            reply: Arc::new(Mutex::new(reply)),
            stop: Arc::default(),
        };
        let (connections, seen, reply, stop) = (
            mock.connections.clone(),
            mock.seen.clone(),
            mock.reply.clone(),
            mock.stop.clone(),
        );
        thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                let Ok((stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                connections.fetch_add(1, Ordering::SeqCst);
                let (seen, reply) = (seen.clone(), reply.lock().unwrap().clone());
                thread::spawn(move || answer(stream, &seen, reply));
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

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

fn answer(stream: TcpStream, seen: &Mutex<Vec<String>>, reply: Reply) {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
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
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    seen.lock().unwrap().push(line.trim().to_string());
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
    let mut stream = stream;
    let _ = stream.write_all(response.as_bytes());
}

/// This test's environment: the shared env lock, a config file (with `token`, a database
/// nothing may open) and, when given, the API base the CLI resolves.
struct Env {
    _guards: Vec<TestEnvVarGuard>,
    _root: tempfile::TempDir,
    _lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

fn env(token: Option<&str>, api: Option<&str>) -> Env {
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
    let mut guards = vec![TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &path,
    )];
    let api = api.map(std::ffi::OsStr::new);
    guards.push(match api {
        Some(api) => {
            TestEnvVarGuard::set_value_after_shared_test_env_lock("AGENTDESK_API_URL", api)
        }
        None => TestEnvVarGuard::capture_after_shared_test_env_lock("AGENTDESK_API_URL"),
    });
    if api.is_none() {
        unsafe { std::env::remove_var("AGENTDESK_API_URL") };
    }
    Env {
        _guards: guards,
        _root: root,
        _lock: lock,
    }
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

// A non-loopback base, or a name that merely looks loopback, is refused before any dial; the
// CLI takes the same path from `AGENTDESK_API_URL`.
#[test]
fn act_cli_terminate_refuses_remote_api_url() {
    let mock = Mock::start(Reply::Json(200, json!({"result": "retired"})));
    let port = mock.addr.port();
    let _env = env(None, Some("http://100.64.0.5:8791"));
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
    assert!(
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(crate::test_support::wait::poll_within(
                async || {
                    let count = mock.connections.load(Ordering::SeqCst);
                    (count != 0)
                        .then_some(())
                        .ok_or_else(|| format!("connection count remains {count}"))
                },
                Duration::from_millis(200),
                "unexpected CLI connection"
            ))
            .is_err(),
        "CLI made an unexpected connection during the observation window"
    );
    assert_eq!(mock.connections.load(Ordering::SeqCst), 0);
}

// Every redirect status is a failure answered by the first server only; its target is never
// dialled, directly or through the CLI.
#[test]
fn act_cli_terminate_never_follows_redirect() {
    let target = Mock::start(Reply::Json(200, json!({"result": "retired"})));
    let location = format!("{}{PATH}", target.base());
    let first = Mock::start(Reply::Json(500, json!({})));
    let _env = env(None, Some(&first.base()));
    for status in [301, 302, 303, 307, 308] {
        first.set(Reply::Redirect(status, location.clone()));
        assert_eq!(
            post_json_local_at(&first.base(), PATH, &body()),
            Err(LocalPostError::Redirect(status))
        );
        let failed = cli().unwrap_err();
        assert!(failed.contains(&format!("Redirect({status})")), "{failed}");
    }
    assert!(
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(crate::test_support::wait::poll_within(
                async || {
                    let count = target.connections.load(Ordering::SeqCst);
                    (count != 0)
                        .then_some(())
                        .ok_or_else(|| format!("connection count remains {count}"))
                },
                Duration::from_millis(500),
                "unexpected CLI connection"
            ))
            .is_err(),
        "CLI made an unexpected connection during the observation window"
    );
    assert_eq!(target.connections.load(Ordering::SeqCst), 0);
    assert_eq!(first.take().len(), 10);
}

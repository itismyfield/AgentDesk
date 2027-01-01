use crate::services::session_host;
use std::collections::HashMap;

use super::*;
use crate::services::tui_prompt_dedupe::binding_events::BindingCause;
use crate::services::tui_prompt_dedupe::{
    clear_claude_session_rotation, runtime_binding_for_tmux_session,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    Forward,
    Drop,
}

type Rule = Arc<dyn Fn(&str, &str, usize) -> Fate + Send + Sync>;

type Attempts = Arc<Mutex<Vec<(String, String, String, String, String, Fate)>>>;

struct Retry {
    _log_root: tempfile::TempDir,
    dir: tempfile::TempDir,
    state: HookServerState,
    receiver: ReceiverThread,
    endpoint: String,
    attempts: Attempts,
    tmux: String,
    a: String,
    workers: Vec<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
}

impl Retry {
    fn new(channel: u64, tmux: &str, rule: Rule) -> Self {
        reset_state_for_tests();
        reset_deferred_adoptions_for_tests();
        let log_root = tempfile::tempdir().unwrap();
        set_test_root(Some(log_root.path()));
        let dir = tempfile::tempdir().unwrap();
        let a = uuid::Uuid::new_v4().to_string();
        let marker = session_host::session_temp_path(tmux, "spawn_nonce");
        std::fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        std::fs::write(&marker, uuid::Uuid::new_v4().simple().to_string()).unwrap();
        let state = HookServerState::new();
        let app = hook_receiver_router_with_state(state.clone());
        let attempts = Attempts::default();
        let proxied = attempts.clone();
        let receiver = ReceiverThread::spawn(log_root.path(), move |listener| {
            proxy_with_rule(listener, app, proxied, rule)
        });
        let endpoint = receiver.endpoint.clone();
        let mut retry = Self {
            _log_root: log_root,
            dir,
            state,
            receiver,
            endpoint,
            attempts,
            tmux: tmux.to_owned(),
            a,
            workers: Vec::new(),
        };
        let a_path = retry.transcript(&retry.a.clone());
        register_provider_session("claude", &retry.a, tmux);
        register_tmux_channel(tmux, channel);
        register_tmux_runtime_binding(tmux, claude(&a_path, &retry.a));
        retry.worker("claude", &retry.a.clone());
        retry
    }

    fn transcript(&self, session: &str) -> PathBuf {
        let path = self.dir.path().join(format!("{session}.jsonl"));
        std::fs::write(&path, format!("{{\"sessionId\":\"{session}\"}}\n")).unwrap();
        path
    }

    fn path(&self, session: &str) -> PathBuf {
        self.dir.path().join(format!("{session}.jsonl"))
    }

    fn worker(&mut self, provider: &str, command: &str) {
        let queue = relay_queue_dir(provider, command).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        self.workers
            .push((stop.clone(), spawn_worker_loop(queue, stop)));
    }

    fn send(&self, provider: &str, event: &str, command: &str, payload: Value) {
        enqueue_non_wait(&self.endpoint, provider, event, command, payload);
    }

    fn hook(&self, event: &str, session: &str, source: Option<&str>) {
        let payload = json!({ "session_id": session, "transcript_path": self.path(session),
            "source": source });
        self.send("claude", event, &self.a, payload);
    }

    fn bound(&self) -> Option<String> {
        runtime_binding_for_tmux_session(&self.tmux).and_then(|b| b.session_id)
    }

    async fn adopted(&self, session: &str) {
        self.until(session, |tq| tq.bound().as_deref() == Some(session))
            .await;
        clear_claude_session_rotation(&self.tmux);
    }

    fn attempts(&self, event: &str) -> Vec<(String, String, String, Fate)> {
        let attempts = self.attempts.lock().unwrap();
        let hits = attempts.iter().filter(|(_, _, e, ..)| e == event);
        hits.map(|(id, _, _, published, deadline, fate)| {
            (id.clone(), published.clone(), deadline.clone(), *fate)
        })
        .collect()
    }

    fn markers(&self, provider: &str) -> usize {
        let dir = failure_marker_dir(provider).unwrap();
        std::fs::read_dir(dir).map_or(0, |d| d.count())
    }

    async fn settled(&self, mut done: impl FnMut(&Self) -> bool) -> bool {
        let deadline = Instant::now() + LIVENESS;
        while !done(self) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        done(self)
    }

    async fn until(&self, label: &str, done: impl FnMut(&Self) -> bool) {
        assert!(self.settled(done).await, "timed out waiting for {label}");
    }
}

impl Drop for Retry {
    fn drop(&mut self) {
        for (stop, _) in &self.workers {
            stop.store(true, Ordering::Release);
        }
        for (_, worker) in self.workers.drain(..) {
            release_worker(worker);
        }
        let stopped = self.receiver.stop();
        set_test_root(None);
        reset_deferred_adoptions_for_tests();
        reset_state_for_tests();
        rethrow_receiver_panic(stopped);
    }
}

async fn proxy_with_rule(
    listener: tokio::net::TcpListener,
    app: Router,
    seen: Attempts,
    rule: Rule,
) {
    let counts: Arc<Mutex<HashMap<String, usize>>> = Arc::default();
    while let Ok((mut socket, _)) = listener.accept().await {
        let (app, seen, rule, counts) = (app.clone(), seen.clone(), rule.clone(), counts.clone());
        let _ = tokio::spawn(async move {
            let encoded = read_async_http_request(&mut socket).await;
            let path = request_path(&encoded);
            let mut parts = path.split('?').next().unwrap_or_default().rsplit('/');
            let event = parts.next().unwrap_or_default().to_owned();
            let provider = parts.next().unwrap_or_default().to_owned();
            let header = |name| request_header(&encoded, name).unwrap_or_default();
            let id = header(RELAY_REQUEST_ID_HEADER);
            let attempt = {
                let mut counts = counts.lock().unwrap();
                let count = counts.entry(id.clone()).or_default();
                *count += 1;
                *count
            };
            let fate = rule(&provider, &event, attempt);
            let (published, deadline) = (
                header(RELAY_PUBLISHED_AT_HEADER),
                header(RELAY_DEADLINE_HEADER),
            );
            seen.lock()
                .unwrap()
                .push((id, provider, event, published, deadline, fate));
            match fate {
                Fate::Drop => drop(socket),
                Fate::Forward => {
                    let (status, body) = forward_read_request(&encoded, app).await;
                    answer_actual_request(&mut socket, status, &body).await;
                }
            }
        })
        .await;
    }
}

async fn forward_read_request(
    encoded: &[u8],
    app: Router,
) -> (axum::http::StatusCode, axum::body::Bytes) {
    let path = request_path(encoded);
    let body_start = http_body_bounds(encoded).unwrap().0;
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(&path)
        .header("content-type", "application/json");
    for name in [
        RELAY_REQUEST_ID_HEADER,
        RELAY_PUBLISHED_AT_HEADER,
        RELAY_DEADLINE_HEADER,
        crate::services::claude_tui::hook_server::relay_receipts::RELAY_RESPOND_BY_HEADER,
    ] {
        if let Some(value) = request_header(encoded, name) {
            request = request.header(name, value);
        }
    }
    let body = Body::from(encoded[body_start..].to_vec());
    let response = app.oneshot(request.body(body).unwrap()).await.unwrap();
    let status = response.status();
    (
        status,
        to_bytes(response.into_body(), usize::MAX).await.unwrap(),
    )
}

fn current_thread() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn compact_retry_and_late_user_input_reach_observers_in_order() {
    let _locks = TqLocks::take();
    current_thread().block_on(async {
        let rule: Rule = Arc::new(|_, event, attempt| match (event, attempt) {
            ("SessionStart", 1) => Fate::Drop,
            _ => Fate::Forward,
        });
        let tq = Retry::new(7_546, "compact-retry", rule);
        let mut observed = tq.state.subscribe();
        for (event, mut body, window) in [
            ("SessionStart", json!({"source":"compact"}), LIVENESS),
            (
                "UserPromptSubmit",
                json!({"prompt":"terminal"}),
                Duration::ZERO,
            ),
        ] {
            body["session_id"] = json!(tq.a);
            body["transcript_path"] = json!(tq.path(&tq.a));
            enqueue_ordered_hook_relay_request(
                &tq.endpoint,
                "claude",
                event,
                &tq.a,
                body,
                Some(window),
            )
            .unwrap();
        }
        for expected in [HookEventKind::SessionStart, HookEventKind::UserPromptSubmit] {
            let event = tokio::time::timeout(LIVENESS, observed.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event.kind, expected);
            assert_eq!(event.session_id, tq.a);
        }
    });
}

#[test]
fn a_session_start_whose_first_send_fails_is_retried_and_adopted() {
    let _locks = TqLocks::take();
    current_thread().block_on(async {
        let rule: Rule = Arc::new(|_, event, attempt| match (event, attempt) {
            ("SessionStart", 1) => Fate::Drop,
            _ => Fate::Forward,
        });
        let tq = Retry::new(7_540, "n2b-h18", rule);
        let (b, c) = (
            uuid::Uuid::new_v4().to_string(),
            uuid::Uuid::new_v4().to_string(),
        );
        for session in [&b, &c] {
            tq.transcript(session);
            tq.hook("UserPromptSubmit", session, None);
            tq.adopted(session).await;
        }
        tq.hook("SessionStart", &b, Some("resume"));
        let resumed = tq
            .settled(|tq| tq.bound().as_deref() == Some(b.as_str()))
            .await;
        let sends = tq.attempts("SessionStart");
        assert!(
            resumed,
            "[H18:session_start_durable] not adopted after {sends:?}"
        );
        assert_eq!(sends.len(), 2, "[H18:session_start_durable] {sends:?}");
        assert_eq!((sends[0].3, sends[1].3), (Fate::Drop, Fate::Forward));
        assert_eq!(sends[0].0, sends[1].0, "same request id");
        assert_eq!(
            (&sends[0].1, &sends[0].2),
            (&sends[1].1, &sends[1].2),
            "same times"
        );
        let log = binding_events_since(7_540, 0).unwrap();
        let last = log.last().unwrap();
        let source = matches!(&last.new, BindingTarget::Source(s) if s.session_id == b);
        assert!(
            source && last.cause == BindingCause::Resume,
            "[H18:session_start_durable]"
        );
        assert!(
            last.evidence.hook_event.is_some(),
            "[H18:session_start_durable] hooked"
        );
        let line =
            std::fs::read_to_string(tq._log_root.path().join("binding_events").join("7540.log"))
                .unwrap();
        let line: Value = serde_json::from_str(line.lines().last().unwrap()).unwrap();
        let logged = chrono::DateTime::parse_from_rfc3339(line["published_at"].as_str().unwrap());
        let sent = chrono::DateTime::parse_from_rfc3339(&sends[1].1);
        assert_eq!(
            logged.unwrap(),
            sent.unwrap(),
            "[H18:session_start_durable] sidecar"
        );
        assert_eq!(tq.markers("claude"), 0, "[H18:no_marker]");
        assert_eq!(tq.bound(), Some(b), "[H18:binding_b]");
    });
}

#[test]
fn a_codex_session_start_whose_first_send_fails_is_resent_before_the_prompt() {
    let _locks = TqLocks::take();
    current_thread().block_on(async {
        let rule: Rule = Arc::new(|_, event, attempt| match (event, attempt) {
            ("SessionStart", 1) => Fate::Drop,
            _ => Fate::Forward,
        });
        let mut tq = Retry::new(7_541, "codex-first-start", rule);
        let session = uuid::Uuid::new_v4().to_string();
        let start = json!({ "session_id": session, "source": "startup" });
        tq.send("codex", "SessionStart", &session, start);
        let prompt = json!({ "session_id": session, "prompt": "hello" });
        tq.send("codex", "UserPromptSubmit", &session, prompt);
        tq.worker("codex", &session);
        tq.until("the prompt", |tq| {
            tq.attempts("UserPromptSubmit").len() == 1
        })
        .await;
        let attempts = tq.attempts.lock().unwrap().clone();
        let seen: Vec<_> = attempts.iter().map(|a| (a.2.as_str(), a.5)).collect();
        assert_eq!(
            seen,
            [
                ("SessionStart", Fate::Drop),
                ("SessionStart", Fate::Forward),
                ("UserPromptSubmit", Fate::Forward),
            ]
        );
        assert_eq!(attempts[0].0, attempts[1].0, "same request id");
        assert_eq!(tq.markers("codex"), 0);
    });
}

#[test]
fn a_permission_claude_ended_while_the_receiver_was_down_is_resent() {
    let _locks = TqLocks::take();
    current_thread().block_on(async {
        let rule: Rule = Arc::new(|_, event, attempt| match (event, attempt) {
            ("PermissionDenied", 1) => Fate::Drop,
            _ => Fate::Forward,
        });
        let tq = Retry::new(7_542, "claude-permission-ended", rule);
        let session = tq.a.clone();
        let ended = json!({ "session_id": session, "tool_name": "Bash",
            "tool_input": { "command": "mkdir third" }, "tool_use_id": "t1" });
        tq.send("claude", "PermissionDenied", &session, ended);
        tq.until("the ended permission", |tq| {
            tq.attempts("PermissionDenied").len() == 2
        })
        .await;
        let attempts = tq.attempts.lock().unwrap().clone();
        assert_eq!(attempts[0].0, attempts[1].0, "same request id");
        assert_eq!(tq.markers("claude"), 0);
    });
}

#[test]
fn a_withheld_hosted_pane_switch_is_resent_through_the_relay_until_admitted() {
    use crate::services::tui_prompt_dedupe::{admit_hosted_execution, withhold_hosted_execution};
    const CHILD: &str = "ADK_TEST_WITHHELD_HOSTED_RELAY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = "a_withheld_hosted_pane_switch_is_resent_through_the_relay_until_admitted";
        let exact = format!("{}::{name}", module_path!().split_once("::").unwrap().1);
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &exact, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let (stdout, stderr) = (
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        assert!(output.status.success(), "{stdout}\n{stderr}");
        assert!(stdout.contains("1 passed; 0 failed"), "{stdout}\n{stderr}");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", root.path());
    let _state = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _rotations = lock_claude_session_rotations_for_tests();
    current_thread().block_on(async {
        let rule: Rule = Arc::new(|_, _, _| Fate::Forward);
        let tq = Retry::new(7_545, "hosted-p7s-relay", rule);
        let tmux = tq.tmux.clone();
        tq.receiver
            .run(move || withhold_hosted_execution(&tmux, Some("n1")));
        let b = uuid::Uuid::new_v4().to_string();
        tq.transcript(&b);
        tq.hook("UserPromptSubmit", &b, None);
        let resent = |tq: &Retry| tq.attempts("UserPromptSubmit").len() >= 3;
        tq.until("resends", resent).await;
        assert_eq!(tq.bound().as_deref(), Some(tq.a.as_str()));

        let tmux = tq.tmux.clone();
        tq.receiver.run(move || admit_hosted_execution(&tmux, "n1"));
        tq.adopted(&b).await;
        let attempts = tq.attempts("UserPromptSubmit");
        let ids: std::collections::HashSet<_> = attempts.iter().map(|a| &a.0).collect();
        assert_eq!(ids.len(), 1, "one request resent unchanged");
    });
}

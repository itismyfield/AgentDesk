#![cfg(unix)]

use super::*;
use crate::services::claude_tui::hook_server::adoption_retry::reset_deferred_adoptions_for_tests;
use crate::services::tui_prompt_dedupe::{
    TEST_LOCK, adopt_claude_continuation_session, claude_session_rotation_for_tmux,
    lock_claude_session_rotations_for_tests, register_provider_session,
    register_rehydrated_tmux_runtime_binding, register_tmux_channel, register_tmux_runtime_binding,
    reset_state_for_tests, runtime_binding_for_tmux_session,
};

thread_local! {
    static LANE_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

fn first_row(session: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({"type": "mode", "sessionId": session})
    )
}

fn named(payload: &str, hook: &HookSignal) -> HookSignal {
    let dir = LANE_DIR.with_borrow(Clone::clone).expect("a lane is open");
    let path = dir.join(format!("{payload}.jsonl")).display().to_string();
    let transcript_path = Some(hook.transcript_path.clone().unwrap_or(path));
    HookSignal {
        transcript_path,
        ..hook.clone()
    }
}

struct Lane {
    root: tempfile::TempDir,
    dir: tempfile::TempDir,
    _rotations: MutexGuard<'static, ()>,
    _state: MutexGuard<'static, ()>,
    _env: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Lane {
    fn new() -> Self {
        let env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let state = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let rotations = lock_claude_session_rotations_for_tests();
        reset_state_for_tests();
        reset_deferred_adoptions_for_tests();
        let root = tempfile::tempdir().unwrap();
        set_test_root(Some(root.path()));
        let dir = tempfile::tempdir().unwrap();
        LANE_DIR.with_borrow_mut(|lane| *lane = Some(dir.path().to_path_buf()));
        Self {
            root,
            dir,
            _rotations: rotations,
            _state: state,
            _env: env,
        }
    }

    fn transcript(&self, session: &str) -> PathBuf {
        let path = self.dir.path().join(format!("{session}.jsonl"));
        fs::write(&path, first_row(session)).unwrap();
        path
    }

    fn log(&self, channel: u64) -> PathBuf {
        let name = format!("{channel}.log");
        self.root.path().join(BINDING_EVENTS_DIR).join(name)
    }
}

impl Drop for Lane {
    fn drop(&mut self) {
        set_test_root(None);
        LANE_DIR.with_borrow_mut(|lane| *lane = None);
        APPEND_FAULT.with(|fault| fault.set(None));
        reset_deferred_adoptions_for_tests();
        reset_state_for_tests();
    }
}

fn claude(path: &Path, session: &str) -> TuiRuntimeBinding {
    TuiRuntimeBinding {
        runtime_kind: RuntimeHandoffKind::ClaudeTui,
        output_path: path.display().to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: Some(session.to_owned()),
        last_offset: 0,
        relay_last_offset: None,
    }
}

fn src(path: &Path, session: &str) -> SourceId {
    source_id(
        Some(session),
        &path.display().to_string(),
        file_identity(&fs::metadata(path).unwrap()),
    )
}

fn hook(event: &str, source: Option<&str>) -> HookSignal {
    let payload = serde_json::json!({ "source": source });
    HookSignal::from_payload(event, &payload)
}

fn adopt(command: &str, payload: &str, hook: &HookSignal) -> Option<(String, String)> {
    adopt_claude_continuation_session(command, payload, &named(payload, hook))
        .expect("binding event persisted")
}

fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn events(channel: u64) -> Vec<BindingEvent> {
    binding_events_since(channel, 0).unwrap()
}

fn bound(tmux: &str) -> (String, Option<String>) {
    let binding = runtime_binding_for_tmux_session(tmux).unwrap();
    (binding.output_path, binding.session_id)
}

fn last_committed(channel: u64) -> Option<SourceId> {
    events(channel)
        .into_iter()
        .rev()
        .find_map(|event| match event.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => Some(source),
            _ => None,
        })
}

#[test]
fn binding_log_distinguishes_missing_and_disabled_roots_and_keeps_faults_armed() {
    use environment::Root;
    let lane = Lane::new();
    let channel = 7_106;
    let missing = Root::Required(None).log_path(channel);
    assert_eq!(
        missing.as_ref().map_err(io::Error::kind),
        Err(io::ErrorKind::NotFound)
    );
    assert_eq!(missing.unwrap_err().to_string(), "runtime root unavailable");

    let required = Root::Required(Some(lane.root.path().to_path_buf()));
    for path in [required.log_path(channel), log_path(channel)] {
        assert_eq!(path.unwrap(), Some(lane.log(channel)));
    }
    set_test_root(None);
    assert_eq!(log_path(channel).unwrap(), None);

    fault("sync").unwrap();
    APPEND_FAULT.set(Some("sync"));
    for (step, expected) in [
        ("sync", Err("injected sync".to_owned())),
        ("write", Ok(())),
        ("sync", Err("injected sync".to_owned())),
    ] {
        assert_eq!(fault(step).map_err(|error| error.to_string()), expected);
    }
    APPEND_FAULT.set(None);
    fault("sync").unwrap();
}

#[test]
fn a_binding_is_logged_under_the_runtime_root_and_reaches_its_subscriber() {
    let runtime = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let transcript = runtime.path().join("session.jsonl");
    fs::write(&transcript, first_row("s-41")).unwrap();
    let seen = subscribe_binding_events(41).unwrap();
    let recorded = record_source(&Proposal {
        channel_id: 41,
        provider: "claude",
        tmux_session: "p5-runtime-root",
        session_id: Some("s-41"),
        path: transcript.to_str().unwrap(),
        replaced: None,
        cause: CauseSource::Observed,
        hook: None,
    });
    assert_eq!(recorded.unwrap(), Committed::Appended);
    assert!(runtime.path().join("binding_events/41.log").is_file());
    assert_eq!(events(41).len(), 1);
    assert_eq!(*seen.borrow(), 1);
}

#[test]
fn crash_leaves_log_and_memory_on_the_same_source() {
    let lane = Lane::new();
    let (channel, tmux) = (7_030, "p5-crash");
    let (a, b, c) = (uuid(), uuid(), uuid());
    let (a_path, b_path, c_path) = (
        lane.transcript(&a),
        lane.transcript(&b),
        lane.transcript(&c),
    );
    filetime::set_file_mtime(&b_path, filetime::FileTime::from_unix_time(20, 0)).unwrap();
    filetime::set_file_mtime(&c_path, filetime::FileTime::from_unix_time(30, 0)).unwrap();
    register_provider_session("claude", &a, tmux);
    register_tmux_channel(tmux, channel);
    register_tmux_runtime_binding(tmux, claude(&a_path, &a));
    assert!(adopt(&a, &b, &hook("stop", None)).is_some());
    let restart = |binding: TuiRuntimeBinding| {
        forget_channel_for_tests(channel);
        reset_state_for_tests();
        register_provider_session("claude", &a, tmux);
        register_rehydrated_tmux_runtime_binding("claude", tmux, channel, binding);
    };

    let mut torn = OpenOptions::new()
        .append(true)
        .open(lane.log(channel))
        .unwrap();
    torn.write_all(b"{\"seq\":3,\"chan").unwrap();
    restart(claude(&b_path, &b));
    assert_eq!(events(channel).len(), 2);
    assert!(fs::read(lane.log(channel)).unwrap().ends_with(b"\n"));
    assert_eq!(
        last_committed(channel).map(|s| s.path),
        Some(PathBuf::from(bound(tmux).0))
    );

    let size = fs::metadata(lane.log(channel)).unwrap().len();
    let rx = subscribe_binding_events(channel).unwrap();
    let held = || {
        let binding = runtime_binding_for_tmux_session(tmux);
        (binding, claude_session_rotation_for_tmux(tmux))
    };
    let before = held();
    APPEND_FAULT.with(|fault| fault.set(Some("sync")));
    assert!(adopt_claude_continuation_session(&a, &c, &named(&c, &hook("stop", None))).is_err());
    let after_failure = held();
    APPEND_FAULT.with(|fault| fault.set(None));
    assert_eq!(
        after_failure, before,
        "binding offsets and rotation unchanged right after the failure"
    );
    assert_eq!(bound(tmux).0, b_path.display().to_string(), "fail-closed");
    assert_eq!(fs::metadata(lane.log(channel)).unwrap().len(), size);
    APPEND_FAULT.with(|fault| fault.set(Some("write")));
    register_tmux_runtime_binding(tmux, claude(&a_path, &a));
    APPEND_FAULT.with(|fault| fault.set(None));
    assert_eq!(
        bound(tmux).0,
        b_path.display().to_string(),
        "registration too"
    );
    assert!(!rx.has_changed().unwrap());
    assert!(adopt(&a, &c, &hook("stop", None)).is_some());
    assert_eq!(
        events(channel).last().map(|e| e.seq),
        Some(3),
        "seq stays contiguous"
    );

    let d = uuid();
    let d_path = lane.transcript(&d);
    let unpublished = claude(&d_path, &d);
    let orphan = Proposal::for_binding(
        Some(channel),
        tmux,
        &unpublished,
        None,
        CauseSource::Observed,
    );
    record_source(&orphan.unwrap()).unwrap();
    restart(claude(&c_path, &c));
    let log = events(channel);
    assert_eq!(
        log.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    assert_eq!(log[4].old, Some(src(&d_path, &d)));
    assert_eq!(
        last_committed(channel).map(|s| s.path),
        Some(PathBuf::from(bound(tmux).0))
    );
}

#[test]
fn log_outage_defers_a_hook_adoption_and_the_idle_poll_adopts_b_without_another_hook() {
    use crate::services::claude_tui::hook_server::relay_receipts::{
        RELAY_DEADLINE_HEADER, RELAY_PUBLISHED_AT_HEADER, RELAY_REQUEST_ID_HEADER,
    };
    use crate::services::claude_tui::hook_server::{
        HookServerState, adoption_retry::deferred_adoption_count, hook_receiver_router_with_state,
        retry_deferred_claude_adoptions,
    };
    use tower::ServiceExt;
    let lane = Lane::new();
    let (channel, tmux) = (7_060, "p5-deferred");
    let (a, b) = (uuid(), uuid());
    let (a_path, b_path) = (lane.transcript(&a), lane.transcript(&b));
    register_provider_session("claude", &a, tmux);
    register_tmux_channel(tmux, channel);
    register_tmux_runtime_binding(tmux, claude(&a_path, &a));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let app = hook_receiver_router_with_state(HookServerState::new());
    let (request_id, now) = (uuid(), Utc::now());
    let payload = serde_json::json!({
        "hook_event_name": "SessionStart",
        "session_id": b,
        "source": "clear",
        "transcript_path": b_path,
    });
    let send = || {
        let request =
            axum::http::Request::post(format!("/hooks/claude/SessionStart?session_id={a}"))
                .header("content-type", "application/json")
                .header(RELAY_REQUEST_ID_HEADER, &request_id)
                .header(RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339())
                .header(
                    RELAY_DEADLINE_HEADER,
                    (now + chrono::Duration::minutes(5)).to_rfc3339(),
                )
                .body(axum::body::Body::from(payload.to_string()))
                .unwrap();
        runtime.block_on(async {
            let response = app.clone().oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            )
        })
    };
    let b_len = fs::metadata(&b_path).unwrap().len();

    APPEND_FAULT.with(|fault| fault.set(Some("write")));
    let (status, body) = send();
    assert_eq!(
        (status, &body["reason"]),
        (425, &serde_json::json!("NotDurable(Append)")),
        "an adoption whose binding event is not durable is not acknowledged"
    );
    assert_eq!(
        send(),
        (status, body),
        "the refused receipt was abandoned, so the same id is judged again"
    );
    retry_deferred_claude_adoptions();
    assert_eq!(
        bound(tmux).0,
        a_path.display().to_string(),
        "still A during the outage"
    );
    assert_eq!(deferred_adoption_count(), 1);

    APPEND_FAULT.with(|fault| fault.set(None));
    retry_deferred_claude_adoptions();
    assert_eq!(bound(tmux), (b_path.display().to_string(), Some(b.clone())));
    assert_eq!(
        fs::metadata(&b_path).unwrap().len(),
        b_len,
        "B did not grow"
    );
    assert_eq!(deferred_adoption_count(), 1, "held until A→B settles");
    crate::services::tui_prompt_dedupe::clear_claude_session_rotation(tmux);
    retry_deferred_claude_adoptions();
    assert_eq!(deferred_adoption_count(), 0);
    let logged = events(channel).len();
    assert_eq!(
        send().0,
        202,
        "the sender's retry is acknowledged once B is logged"
    );
    assert_eq!(events(channel).len(), logged, "the retry adds no record");
    let switch = events(channel).pop().unwrap();
    assert_eq!(switch.new, BindingTarget::Source(src(&b_path, &b)));
    assert_eq!(
        switch.cause,
        BindingCause::Clear,
        "the original hook is the evidence"
    );
    assert_eq!(switch.evidence.hook_event.as_deref(), Some("session_start"));
}

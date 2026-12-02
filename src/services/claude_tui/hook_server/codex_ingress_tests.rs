use crate::config::TestEnvVarGuard as Guard;
use crate::services::agent_protocol::{RuntimeHandoff, RuntimeHandoffKind, StreamMessage};
use crate::services::claude_tui::hook_server::*;
use crate::services::codex_tui::{rollout_index, session};
use crate::services::tui_prompt_dedupe as dedupe;
use axum::Router;
use chrono::Utc;
use dedupe::binding_context::{
    BINDING_HEADER, BindingContext, CapturedContext, HookBindingEnvelope, ObservedHookProcess,
    PreparedIncarnation,
};
use dedupe::binding_events::{self, APPEND_FAULT, BindingEvent, BindingTarget};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tower::ServiceExt;

#[path = "codex_herdr_ingress_tests.rs"]
mod codex_herdr_ingress_tests;

struct Harness {
    _env: Vec<Guard>,
    _lock: std::sync::MutexGuard<'static, ()>,
    root: tempfile::TempDir,
    requests:
        std::cell::RefCell<std::collections::HashMap<String, (axum::http::HeaderMap, String)>>,
    context: BindingContext,
    app: Router,
    state: HookServerState,
    rt: tokio::runtime::Runtime,
    command: String,
    payload: Value,
    header: Value,
    path: PathBuf,
    // Last field: the env guards above restore while this lock is still held.
    _env_lock: crate::config::test_env_lock::SharedTestEnvLockGuard,
}

impl Harness {
    fn new() -> Self {
        let env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let lock = dedupe::TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (root, env) = dedupe::binding_context::tests::fixture_after_shared_test_env_lock();
        let home = root.path().join("launch-home");
        let home_env = Guard::set_path_after_shared_test_env_lock("CODEX_HOME", &home);
        dedupe::reset_state_for_tests();
        binding_events::set_test_root(Some(root.path()));
        let data: Value = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/hook_payload/codex-0.157.1.json"
        ))
        .unwrap();
        let run = &data["runs"][1];
        let start = &run["events"][0];
        let clear = &run["events"][3];
        let command = clear["command_session_id"].as_str().unwrap().to_owned();
        let prepared = PreparedIncarnation::prepare_at(
            "codex",
            "codex-ingress-test",
            Some(8745),
            start["payload"]["session_id"].as_str(),
            false,
            Some(home.join("sessions")),
        )
        .unwrap();
        let context = prepared.context;
        let marker =
            crate::services::tmux_common::session_temp_path(&context.tmux_session, "spawn_nonce");
        fs::create_dir_all(Path::new(&marker).parent().unwrap()).unwrap();
        fs::write(marker, &context.execution_nonce).unwrap();
        let local = |payload: &Value| {
            home.join("sessions").join(
                payload["transcript_path"]
                    .as_str()
                    .unwrap()
                    .split_once("/.codex/sessions/")
                    .unwrap()
                    .1,
            )
        };
        let old = local(&start["payload"]);
        write(&old, &run["rollout_session_meta"][0]);
        let path = local(&clear["payload"]);
        let mut payload = clear["payload"].clone();
        payload["transcript_path"] = json!(path);
        dedupe::register_provider_session("codex", &command, &context.tmux_session);
        dedupe::register_tmux_channel(&context.tmux_session, 8745);
        session::install_codex_tui_runtime_binding(
            &context.tmux_session,
            Some(19),
            dedupe::TuiRuntimeBinding {
                runtime_kind: RuntimeHandoffKind::CodexTui,
                output_path: old.display().to_string(),
                relay_output_path: None,
                input_fifo_path: None,
                session_id: start["payload"]["session_id"].as_str().map(str::to_owned),
                last_offset: 19,
                relay_last_offset: Some(19),
            },
        );
        let state = HookServerState::new();
        Self {
            _env: std::iter::once(home_env).chain(env).collect(),
            _lock: lock,
            root,
            context,
            requests: Default::default(),
            app: hook_receiver_router_with_state(state.clone()),
            state,
            rt: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
            command,
            payload,
            header: run["rollout_session_meta"][1].clone(),
            path,
            _env_lock: env_lock,
        }
    }

    fn send(&self, payload: &Value, context: Option<BindingContext>, id: &str) -> (u16, Value) {
        let (headers, body) = self
            .requests
            .borrow_mut()
            .entry(id.to_owned())
            .or_insert_with(|| {
                let envelope = HookBindingEnvelope {
                    context: context.map(Box::new).map_or_else(
                        || {
                            CapturedContext::Absent(
                                dedupe::binding_context::AbsentReason::LegacyRequest,
                            )
                        },
                        CapturedContext::Captured,
                    ),
                    observed: ObservedHookProcess::default(),
                };
                let now = Utc::now();
                let mut headers = axum::http::HeaderMap::new();
                for (name, value) in [
                    ("content-type", "application/json".to_owned()),
                    (BINDING_HEADER, envelope.encode().unwrap()),
                    (
                        relay_receipts::RELAY_REQUEST_ID_HEADER,
                        uuid::Uuid::new_v4().to_string(),
                    ),
                    (relay_receipts::RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339()),
                    (
                        relay_receipts::RELAY_DEADLINE_HEADER,
                        (now + chrono::Duration::minutes(5)).to_rfc3339(),
                    ),
                ] {
                    headers.insert(name, value.parse().unwrap());
                }
                (headers, payload.to_string())
            })
            .clone();
        let mut req = axum::http::Request::post(format!(
            "/hooks/codex/SessionStart?session_id={}",
            self.command
        ))
        .body(axum::body::Body::from(body))
        .unwrap();
        *req.headers_mut() = headers;
        self.rt.block_on(async {
            let response = self.app.clone().oneshot(req).await.unwrap();
            let status = response.status().as_u16();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap())
        })
    }
    fn hook(&self) -> (u16, Value) {
        self.send(
            &self.payload,
            Some(self.context.clone()),
            &uuid::Uuid::new_v4().to_string(),
        )
    }
    fn binding(&self) -> dedupe::TuiRuntimeBinding {
        dedupe::runtime_binding_for_tmux_session(&self.context.tmux_session).unwrap()
    }
    fn events(&self) -> Vec<BindingEvent> {
        binding_events::binding_events_since(8745, 0).unwrap()
    }
    fn snapshot(
        &self,
    ) -> (
        dedupe::TuiRuntimeBinding,
        Vec<BindingEvent>,
        session::CodexTuiRolloutMarker,
    ) {
        (
            self.binding(),
            self.events(),
            session::read_codex_tui_rollout_marker(&self.context.tmux_session).unwrap(),
        )
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        APPEND_FAULT.with(|s| s.set(None));
        binding_events::set_test_root(None);
        dedupe::reset_state_for_tests();
    }
}
fn write(path: &Path, header: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, format!("{header}\n")).unwrap();
}
fn source(event: &BindingEvent) -> &binding_events::SourceId {
    match &event.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => source,
        other => panic!("expected verified source, got {other:?}"),
    }
}

#[test]
fn codex_marker_failure_retries_the_durable_source_without_a_duplicate_event() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new();
    write(&h.path, &h.header);
    let before = h.snapshot();
    let path = crate::services::tmux_common::session_temp_path(
        &h.context.tmux_session,
        crate::services::tmux_common::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
    );
    let permissions = fs::metadata(&path).unwrap().permissions();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let result = h.send(&h.payload, Some(h.context.clone()), "marker-failure");
    fs::set_permissions(&path, permissions).unwrap();
    assert_eq!(result.0, 425, "marker failure must be retried");
    assert_eq!(h.binding(), before.0);
    assert_eq!(h.snapshot().2, before.2);
    assert_eq!(h.events().len(), before.1.len() + 1);
    assert_eq!(
        h.send(&h.payload, Some(h.context.clone()), "marker-failure")
            .0,
        202
    );
    let after = h.snapshot();
    assert_eq!(
        h.events().len(),
        before.1.len() + 1,
        "retry must reuse durable Source"
    );
    assert_eq!(
        h.binding().session_id.as_deref(),
        h.payload["session_id"].as_str()
    );
    assert_eq!(
        h.send(&h.payload, Some(h.context.clone()), "marker-failure")
            .0,
        202
    );
    assert_eq!(
        h.snapshot(),
        after,
        "cached receipt must not repeat adoption"
    );
}

#[test]
fn codex_restore_after_a_crash_between_source_and_marker_completes_the_hook_source() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new();
    let _tmux = dedupe::binding_context::tests::fake_tmux(h.root.path());
    write(&h.path, &h.header);
    let marker = crate::services::tmux_common::session_temp_path(
        &h.context.tmux_session,
        crate::services::tmux_common::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
    );
    let permissions = fs::metadata(&marker).unwrap().permissions();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o400)).unwrap();
    let crashed = h.send(&h.payload, Some(h.context.clone()), "crash");
    fs::set_permissions(&marker, permissions).unwrap();
    assert_eq!(crashed.0, 425);
    let events = h.events();
    let current = source(events.last().unwrap()).clone();
    let marker_path = || {
        session::read_codex_tui_rollout_marker(&h.context.tmux_session)
            .unwrap()
            .rollout_path
    };
    assert_eq!(current.path, h.path.canonicalize().unwrap());
    assert_ne!(
        marker_path(),
        current.path,
        "marker still names the old source"
    );
    dedupe::reset_state_for_tests();
    binding_events::forget_channel_for_tests(8745);
    dedupe::register_provider_session("codex", &h.command, &h.context.tmux_session);
    let restored = crate::services::discord::rehydrate_codex_tui_binding_for_tests(
        &h.context.tmux_session,
        8745,
    )
    .expect("restore must register the live pane");
    let expected = current.path.display().to_string();
    assert_eq!(
        restored.output_path, expected,
        "restore must complete the hook source"
    );
    assert_eq!(h.binding().output_path, expected);
    assert_eq!(
        marker_path(),
        current.path,
        "restore must roll the marker forward"
    );
    assert_eq!(
        h.events(),
        events,
        "restore must not record the retired marker source as a new transition"
    );
    let (status, body) = h.send(&h.payload, Some(h.context.clone()), "crash");
    assert_eq!(
        status, 202,
        "the abandoned receipt must be acknowledged after restore"
    );
    assert_ne!(
        body["binding_observation"], "NotApplicable(CodexSourceRejected)",
        "the restored source must keep accepting its hooks"
    );
    assert_eq!(h.events(), events, "retry must reuse the durable Source");
}

/// Sets the hook switch, or leaves it unset for `None`; restored on drop.
fn hooks_switch(value: Option<&str>) -> Guard {
    let guard = Guard::capture_after_shared_test_env_lock("AGENTDESK_CODEX_DIRECT_TUI_HOOKS");
    match value {
        Some(value) => unsafe { std::env::set_var("AGENTDESK_CODEX_DIRECT_TUI_HOOKS", value) },
        None => unsafe { std::env::remove_var("AGENTDESK_CODEX_DIRECT_TUI_HOOKS") },
    }
    guard
}

/// A live pane whose capture fails, so a rollout-reported ready composer is taken as ready.
fn live_tmux(root: &Path) -> Guard {
    use std::os::unix::fs::PermissionsExt;
    let stub = "#!/bin/bash\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    capture-pane) exit 1 ;;\n    list-panes) echo 0; exit 0 ;;\n  esac\ndone\nexit 0\n";
    fs::write(root.join("tmux"), stub).unwrap();
    fs::set_permissions(root.join("tmux"), fs::Permissions::from_mode(0o700)).unwrap();
    Guard::prepend_path_after_shared_test_env_lock(root)
}

/// Runs the production post-tail handoff of `tail` with a ready composer and returns what the bridge got.
fn post_tail(h: &Harness, tail: &dedupe::TuiRuntimeBinding) -> Vec<StreamMessage> {
    crate::services::codex_tui::input::record_rollout_composer_ready(&h.context.tmux_session);
    let (sender, receiver) = std::sync::mpsc::channel();
    crate::services::codex::emit_codex_tui_post_tail_handoff(
        crate::services::codex_tui::rollout_tail::CodexTuiTailResult {
            read_result: crate::services::provider::ReadOutputResult::Completed { offset: 19 },
            rollout_path: PathBuf::from(&tail.output_path),
            final_offset: 19,
            session_id: tail.session_id.clone(),
        },
        sender,
        None,
        &h.context.tmux_session,
    )
    .unwrap();
    receiver.try_iter().collect()
}

fn handed_off(messages: &[StreamMessage], tail: &dedupe::TuiRuntimeBinding) -> bool {
    messages.iter().any(|message| {
        matches!(
            message,
            StreamMessage::RuntimeReady {
                handoff: RuntimeHandoff::CodexTui { rollout_path, .. },
            } if *rollout_path == tail.output_path
        )
    })
}

fn corrupt_binding_log(h: &Harness) {
    let log = h
        .root
        .path()
        .join(binding_events::BINDING_EVENTS_DIR)
        .join("8745.log");
    let mut text = fs::read_to_string(&log).unwrap();
    text.push_str("{not json\n");
    fs::write(&log, text).unwrap();
}

fn marker_path(h: &Harness) -> PathBuf {
    session::read_codex_tui_rollout_marker(&h.context.tmux_session)
        .unwrap()
        .rollout_path
}

#[test]
fn codex_tail_with_hooks_on_is_held_when_the_hook_history_is_unreadable() {
    let h = Harness::new();
    let _tmux = live_tmux(h.root.path());
    let _hooks = hooks_switch(Some("1"));
    let old = h.binding();
    write(&h.path, &h.header);
    assert_eq!(h.hook().0, 202);
    let hooked = h.binding();
    let hooked_marker = marker_path(&h);
    assert_ne!(hooked.output_path, old.output_path);
    corrupt_binding_log(&h);
    let messages = post_tail(&h, &old);
    assert_eq!(
        (h.binding(), marker_path(&h)),
        (hooked, hooked_marker),
        "[T1:held] an unreadable history must not let the old tail reclaim the hook source"
    );
    assert!(
        !handed_off(&messages, &old),
        "[T1:held] the held tail must not reach the bridge"
    );
}


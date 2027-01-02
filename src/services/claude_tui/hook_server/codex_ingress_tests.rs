use crate::config::TestEnvVarGuard as Guard;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::hook_server::*;
use crate::services::codex_tui::session;
use crate::services::session_host;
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

#[path = "codex_hosted_ingress_tests.rs"]
mod codex_hosted_ingress_tests;

struct Harness {
    _env: Vec<Guard>,
    _lock: std::sync::MutexGuard<'static, ()>,
    root: tempfile::TempDir,
    requests:
        std::cell::RefCell<std::collections::HashMap<String, (axum::http::HeaderMap, String)>>,
    context: BindingContext,
    app: Router,
    rt: tokio::runtime::Runtime,
    command: String,
    payload: Value,
    header: Value,
    path: PathBuf,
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
        let marker = session_host::session_temp_path(&context.tmux_session, "spawn_nonce");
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
            app: hook_receiver_router_with_state(state),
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
fn codex_clear_fixture_binds_the_verified_rollout_and_preserves_repeat_cursor() {
    let h = Harness::new();
    write(&h.path, &h.header);
    let before = h.events().len();
    assert_eq!(h.hook().0, 202);
    assert_eq!(
        h.binding().output_path,
        h.path.canonicalize().unwrap().display().to_string(),
        "clear must bind the verified new rollout"
    );
    let events = h.events();
    assert_eq!(events.len(), before + 1);
    let event = events.last().unwrap();
    assert_eq!(source(event).path, h.path.canonicalize().unwrap());
    assert_eq!(
        source(event).session_id,
        h.payload["session_id"].as_str().unwrap()
    );
    assert_eq!(
        event.execution_nonce.as_deref(),
        Some(h.context.execution_nonce.as_str())
    );
    assert_eq!(event.cause, binding_events::BindingCause::Clear);
    assert_eq!(
        binding_events::latest_clear(event.channel_id).unwrap(),
        Some(event.evidence.received_at)
    );
    assert_eq!(event.evidence.hook_event.as_deref(), Some("session_start"));
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(&h.path).unwrap();
    assert_eq!(
        (source(event).dev, source(event).ino),
        (meta.dev(), meta.ino())
    );
    let marker = session::read_codex_tui_rollout_marker(&h.context.tmux_session).unwrap();
    assert_eq!(marker.rollout_path, source(event).path);
    assert_eq!(marker.session_id, h.binding().session_id);
    assert_eq!(h.binding().last_offset, 0);
    let stable = h.snapshot();
    assert_eq!(h.hook().0, 202);
    assert_eq!(
        h.snapshot(),
        stable,
        "repeat hook must preserve the source cursor"
    );
}

#[test]
fn tmux_clear_binds_a_late_rollout_without_another_hook() {
    let h = Harness::new();
    assert_eq!(h.hook().0, 202);
    let pending = h.events().pop().unwrap();
    assert!(matches!(pending.new, BindingTarget::Pending { .. }));
    let clear_at = || binding_events::latest_clear(pending.channel_id).unwrap();
    assert_eq!(clear_at(), Some(pending.evidence.received_at));
    write(&h.path, &h.header);
    dedupe::resolve_pending_codex_sources();
    assert_eq!(
        h.binding().session_id.as_deref(),
        h.payload["session_id"].as_str()
    );
    assert!(matches!(h.events().pop().unwrap().new,
        BindingTarget::Resolved { pending_seq, source }
        if pending_seq == pending.seq && source.path == h.path.canonicalize().unwrap()));
    assert_eq!(clear_at(), Some(pending.evidence.received_at));
}

#[test]
fn codex_permanent_rejections_leave_binding_log_and_cursor_untouched() {
    let h = Harness::new();
    write(&h.path, &h.header);
    let stable = h.snapshot();
    for problem in [
        "filename",
        "source",
        "subagent",
        "parent_thread_id",
        "outside",
    ] {
        let mut payload = h.payload.clone();
        match problem {
            "filename" => payload["transcript_path"] = json!(h.path.with_file_name("wrong.jsonl")),
            "source" => {
                let mut header = h.header.clone();
                header["payload"]["source"] = json!("exec");
                write(&h.path, &header);
            }
            "subagent" | "parent_thread_id" => {
                let captured: Value = serde_json::from_str(include_str!(
                    "../../../../tests/fixtures/tui_input/codex-subagent-session-meta.json"
                ))
                .unwrap();
                let mut header = h.header.clone();
                if problem == "subagent" {
                    header["payload"]["source"] = captured["payload"]["source"].clone();
                } else {
                    header["payload"]["parent_thread_id"] =
                        captured["payload"]["parent_thread_id"].clone();
                }
                write(&h.path, &header);
            }
            _ => {
                let outside = h.root.path().join(h.path.file_name().unwrap());
                write(&outside, &h.header);
                payload["transcript_path"] = json!(outside);
            }
        }
        let (status, body) = h.send(&payload, Some(h.context.clone()), problem);
        assert_eq!(status, 202);
        assert_eq!(
            h.snapshot(),
            stable,
            "permanent rejection must not become Pending or move binding/log/cursor: {problem}"
        );
        assert_eq!(
            body["binding_observation"], "NotApplicable(CodexSourceRejected)",
            "permanent rejection must be observable, not Proceed"
        );
    }
}

#[test]
fn codex_successive_clear_hooks_cannot_rebind_a_retired_session() {
    let h = Harness::new();
    let first = h.binding();
    write(&h.path, &h.header);
    assert_eq!(h.hook().0, 202);
    let id = uuid::Uuid::new_v4().to_string();
    let next = h
        .path
        .with_file_name(format!("rollout-2026-09-27T21-06-14-{id}.jsonl"));
    let mut header = h.header.clone();
    header["payload"]["id"] = json!(id);
    write(&next, &header);
    let mut payload = h.payload.clone();
    payload["session_id"] = json!(id);
    payload["transcript_path"] = json!(next);
    assert_eq!(
        h.send(&payload, Some(h.context.clone()), "next-clear").0,
        202
    );
    let stable = h.snapshot();
    for (id, path) in [
        (first.session_id.unwrap(), first.output_path),
        (
            h.payload["session_id"].as_str().unwrap().to_owned(),
            h.path.display().to_string(),
        ),
    ] {
        payload["session_id"] = json!(id);
        payload["transcript_path"] = json!(path);
        let (_, body) = h.send(&payload, Some(h.context.clone()), &format!("late-{id}"));
        assert_eq!(
            h.snapshot(),
            stable,
            "late known source must not reverse a clear"
        );
        assert_eq!(
            body["binding_observation"],
            "NotApplicable(CodexSourceRejected)"
        );
    }
}

#[test]
fn codex_pending_claim_cannot_override_a_later_verified_source() {
    let h = Harness::new();
    assert_eq!(h.hook().0, 202);
    let id = uuid::Uuid::new_v4().to_string();
    let next = h
        .path
        .with_file_name(format!("rollout-2026-09-27T21-06-14-{id}.jsonl"));
    let mut header = h.header.clone();
    header["payload"]["id"] = json!(id);
    write(&next, &header);
    let mut payload = h.payload.clone();
    payload["session_id"] = json!(id);
    payload["transcript_path"] = json!(next);
    assert_eq!(h.send(&payload, Some(h.context.clone()), "newer").0, 202);
    let stable = h.snapshot();
    write(&h.path, &h.header);
    assert_eq!(
        h.hook().1["binding_observation"],
        "NotApplicable(CodexSourceRejected)"
    );
    assert_eq!(
        h.snapshot(),
        stable,
        "superseded Pending cannot overwrite Source"
    );
}

#[test]
fn codex_restore_after_a_crash_between_source_and_marker_completes_the_hook_source() {
    use std::os::unix::fs::PermissionsExt;
    let h = Harness::new();
    write(&h.path, &h.header);
    let marker = session_host::session_temp_path(
        &h.context.tmux_session,
        session_host::CODEX_TUI_ROLLOUT_MARKER_TEMP_EXT,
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
    let stale = session::read_codex_tui_rollout_marker(&h.context.tmux_session).unwrap();
    let restored = crate::services::chat::recovery::codex_marker::codex_tui_rehydrated_binding_from_rollout_path(
        &h.context.tmux_session,
        &stale.rollout_path,
        stale.session_id,
    )
    .unwrap();
    assert!(
        dedupe::register_rehydrated_tmux_runtime_binding(
            "codex",
            &h.context.tmux_session,
            8745,
            restored,
        ),
        "restore must register the live pane"
    );
    let expected = current.path.display().to_string();
    assert_eq!(
        h.binding().output_path,
        expected,
        "restore must complete the hook source"
    );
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

#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::MutexGuard;

use axum::Router;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::claude_tui::hook_registry::{self, RegistryKey};
#[cfg(test)]
use crate::services::claude_tui::hook_server::adoption_retry::deferred_adoption_count;
use crate::services::claude_tui::hook_server::adoption_retry::reset_deferred_adoptions_for_tests;
use crate::services::claude_tui::hook_server::relay_receipts::{
    RELAY_DEADLINE_HEADER, RELAY_PUBLISHED_AT_HEADER, RELAY_REQUEST_ID_HEADER,
    RELAY_RESPOND_BY_HEADER,
};
#[cfg(test)]
use crate::services::claude_tui::hook_server::retry_deferred_claude_adoptions;
use crate::services::claude_tui::hook_server::{
    HookEvent, HookServerState, hook_receiver_router_with_state,
};
use crate::services::tui_prompt_dedupe::binding_events::{
    APPEND_FAULT, BindingEvent, BindingTarget, SourceId, binding_events_since,
    forget_channel_for_tests, log_path, set_test_root,
};
use crate::services::tui_prompt_dedupe::{
    TEST_LOCK, TuiRuntimeBinding, lock_claude_session_rotations_for_tests,
    register_provider_session, register_tmux_channel, register_tmux_runtime_binding,
    reset_state_for_tests,
};
#[cfg(test)]
use crate::services::tui_prompt_dedupe::{
    clear_claude_session_rotation, register_rehydrated_tmux_runtime_binding,
    runtime_binding_for_tmux_session,
};

#[cfg(test)]
/// How long a wait for something that must happen polls before failing: a hang detector, not a
/// bound of the contract, so a slow runner only makes a broken build fail later.
const LIVENESS: std::time::Duration = std::time::Duration::from_secs(10);

/// Marks the fixture's saved pin as committed before this host booted.
pub fn backdate_fixture_pin(channel: u64, source: &SourceId) {
    let path = log_path(channel).unwrap().unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let mut records: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let source = json!(source);
    let pin = records.iter_mut().rev().find(|record| {
        record["verified"] == true
            && (record["new"]["source"] == source || record["new"]["resolved"]["source"] == source)
    });
    pin.expect("verified fixture pin")["committed_at"] =
        json!(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH);
    let mut journal = Vec::new();
    for record in records {
        serde_json::to_writer(&mut journal, &record).unwrap();
        journal.push(b'\n');
    }
    fs::write(path, journal).unwrap();
    forget_channel_for_tests(channel);
}

/// One receiver over a scratch binding log, with the dedupe state held for the test.
pub struct Ingress {
    _root: tempfile::TempDir,
    dir: tempfile::TempDir,
    pub state: HookServerState,
    app: Router,
    pins: std::cell::RefCell<HashMap<String, (String, Value, HeaderMap)>>,
    runtime: tokio::runtime::Runtime,
    _rotations: MutexGuard<'static, ()>,
    _state: MutexGuard<'static, ()>,
}

impl Default for Ingress {
    fn default() -> Self {
        Self::new()
    }
}

impl Ingress {
    pub fn new() -> Self {
        let state_lock = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let rotations = lock_claude_session_rotations_for_tests();
        reset_state_for_tests();
        reset_deferred_adoptions_for_tests();
        set_discovery_pending_for_tests(false);
        let root = tempfile::tempdir().unwrap();
        set_test_root(Some(root.path()));
        let state = HookServerState::new();
        Self {
            _root: root,
            dir: tempfile::tempdir().unwrap(),
            app: hook_receiver_router_with_state(state.clone()),
            state,
            pins: Default::default(),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
            _rotations: rotations,
            _state: state_lock,
        }
    }

    pub fn hold_discovery(&self) {
        set_discovery_pending_for_tests(true);
    }

    pub fn path(&self, session: &str) -> PathBuf {
        self.dir.path().join(format!("{session}.jsonl"))
    }

    pub fn transcript(&self, session: &str) -> PathBuf {
        let path = self.path(session);
        let row = json!({"type": "mode", "sessionId": session});
        fs::write(&path, format!("{row}\n")).unwrap();
        path
    }

    /// A managed Claude pane bound to `a`, logging to `channel`.
    pub fn pane(&self, tmux: &str, channel: u64, a: &str) -> PathBuf {
        let a_path = self.transcript(a);
        register_provider_session("claude", a, tmux);
        register_tmux_channel(tmux, channel);
        register_tmux_runtime_binding(tmux, claude(&a_path, a));
        a_path
    }

    pub fn payload(&self, session: &str, source: Option<&str>) -> Value {
        json!({ "session_id": session, "source": source, "transcript_path": self.path(session) })
    }

    pub(crate) fn send(
        &self,
        uri: &str,
        payload: &Value,
        request_id: Option<&str>,
    ) -> (u16, Value) {
        self.send_envelope(uri, payload, request_id, None)
    }

    pub fn send_envelope(
        &self,
        uri: &str,
        payload: &Value,
        request_id: Option<&str>,
        envelope: Option<&str>,
    ) -> (u16, Value) {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        if let Some(envelope) = envelope {
            headers.insert(
                crate::services::tui_prompt_dedupe::binding_context::BINDING_HEADER,
                envelope.parse().unwrap(),
            );
        }
        let mut frozen_payload = payload.clone();
        let mut frozen_uri = uri.to_owned();
        if let Some(request_id) = request_id {
            let mut pins = self.pins.borrow_mut();
            let pin = pins.entry(request_id.to_owned()).or_insert_with(|| {
                let now = chrono::Utc::now();
                headers.insert(RELAY_REQUEST_ID_HEADER, request_id.parse().unwrap());
                headers.insert(RELAY_PUBLISHED_AT_HEADER, now.to_rfc3339().parse().unwrap());
                headers.insert(
                    RELAY_DEADLINE_HEADER,
                    (now + chrono::Duration::minutes(5))
                        .to_rfc3339()
                        .parse()
                        .unwrap(),
                );
                headers.insert(
                    RELAY_RESPOND_BY_HEADER,
                    (now + chrono::Duration::minutes(4))
                        .to_rfc3339()
                        .parse()
                        .unwrap(),
                );
                (uri.to_owned(), payload.clone(), headers.clone())
            });
            assert_eq!(
                (&pin.0, &pin.1),
                (&uri.to_owned(), payload),
                "retry must keep URI and payload"
            );
            assert_eq!(
                pin.2
                    .get(crate::services::tui_prompt_dedupe::binding_context::BINDING_HEADER),
                headers.get(crate::services::tui_prompt_dedupe::binding_context::BINDING_HEADER),
                "retry must keep binding envelope"
            );
            (frozen_uri, frozen_payload, headers) = pin.clone();
        }
        let mut request = axum::http::Request::post(frozen_uri);
        *request.headers_mut().unwrap() = headers;
        let request = request
            .body(axum::body::Body::from(frozen_payload.to_string()))
            .unwrap();
        self.runtime.block_on(async {
            let response = self.app.clone().oneshot(request).await.unwrap();
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, serde_json::from_slice(&body).unwrap())
        })
    }

    pub fn claude_hook(
        &self,
        event: &str,
        command: &str,
        payload: &Value,
        id: Option<&str>,
    ) -> u16 {
        let uri = format!("/hooks/claude/{event}?session_id={command}");
        self.send(&uri, payload, id).0
    }

    /// Seeds one memento recall whose feedback the next Stop of `session` must flush.
    pub fn seed_feedback(&self, session: &str) {
        let recall = json!({
            "tool_name": "mcp__memento__recall",
            "tool_response": {"_meta": {"searchEventId": "4308"}}
        });
        let uri = format!("/hooks/claude/PostToolUse?session_id={session}");
        assert_eq!(self.send(&uri, &recall, None).0, 202);
        assert_eq!(self.state.memento_feedback.pending_count(session), 1);
    }
}

impl Drop for Ingress {
    fn drop(&mut self) {
        set_test_root(None);
        APPEND_FAULT.with(|fault| fault.set(None));
        set_discovery_pending_for_tests(false);
        reset_deferred_adoptions_for_tests();
        reset_state_for_tests();
    }
}

#[cfg(test)]
#[path = "native_clear_fence_tests.rs"]
mod native_clear_fence_tests;

#[cfg(test)]
#[path = "same_session_source_tests.rs"]
mod same_session_source_tests;

#[cfg(test)]
#[path = "resume_renumber_tests.rs"]
mod resume_renumber_tests;

pub fn claude(path: &std::path::Path, session: &str) -> TuiRuntimeBinding {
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

pub fn uuid() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn events(channel: u64) -> Vec<BindingEvent> {
    binding_events_since(channel, 0).unwrap()
}

pub fn pending_lines(channel: u64, session: &str) -> usize {
    let is_pending = |e: &BindingEvent| matches!(&e.new, BindingTarget::Pending { payload_session_id, .. } if payload_session_id == session);
    events(channel).iter().filter(|e| is_pending(e)).count()
}

pub fn buffered(session: &str) -> usize {
    let key = RegistryKey::new("claude", Some(session), None).unwrap();
    hook_registry::global().buffered_len(&key)
}

pub fn drain(rx: &mut tokio::sync::broadcast::Receiver<HookEvent>) -> usize {
    std::iter::from_fn(|| rx.try_recv().ok()).count()
}

#[cfg(test)]
fn check_refused_until_durable(fault: &'static str) {
    let ingress = Ingress::new();
    let (channel, tmux) = (7_400, "ingress-fault");
    let (a, b, request_id) = (uuid(), uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    let fork = ingress.payload(&b, Some("fork"));
    let before = events(channel).len();
    let base = buffered(&a);
    let mut rx = ingress.state.subscribe();

    APPEND_FAULT.with(|slot| slot.set(Some(fault)));
    let (status, body) = ingress.send(
        &format!("/hooks/claude/SessionStart?session_id={a}"),
        &fork,
        Some(&request_id),
    );
    assert_eq!(status, 425, "first send status == 425 ({fault}): {body}");
    assert_eq!(
        events(channel).len(),
        before,
        "no line survives a failed {fault}"
    );

    assert_eq!(
        (buffered(&a) - base, buffered(&b), drain(&mut rx)),
        (0, 0, 0)
    );
    APPEND_FAULT.with(|slot| slot.set(None));
    let resend = ingress.claude_hook("SessionStart", &a, &fork, Some(&request_id));
    assert_eq!(resend, 202, "resend.status == 202");
    assert_eq!(pending_lines(channel, &b), 1, "Pending line count == 1");
    assert_eq!(
        events(channel).len(),
        before + 1,
        "accepted adds exactly one log line"
    );
    assert_eq!(
        (buffered(&a) - base, buffered(&b), drain(&mut rx)),
        (1, 0, 1)
    );
    let logged = events(channel).len();
    let cached = ingress.claude_hook("SessionStart", &a, &fork, Some(&request_id));
    assert_ne!(cached, 409, "same pin never conflicts (409)");
    assert_eq!(cached, 202, "cached status == 202");
    assert_eq!(events(channel).len(), logged);
    assert_eq!(
        (buffered(&a) - base, buffered(&b), drain(&mut rx)),
        (1, 0, 0)
    );
}

#[test]
fn a_pending_write_failure_is_refused_and_the_same_request_is_acknowledged_once_logged() {
    check_refused_until_durable("write");
}


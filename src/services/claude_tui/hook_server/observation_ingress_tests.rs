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
        let log_root = root.path().to_path_buf();
        let state = HookServerState::new();
        Self {
            _root: root,
            dir: tempfile::tempdir().unwrap(),
            app: hook_receiver_router_with_state(state.clone()),
            state,
            pins: Default::default(),
            runtime: tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .on_thread_start(move || set_test_root(Some(&log_root)))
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

#[cfg(test)]
fn session_lines(channel: u64, session: &str) -> Vec<u64> {
    let names = |e: &BindingEvent| match &e.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
            source.session_id == session
        }
        _ => false,
    };
    events(channel)
        .into_iter()
        .filter(|e| names(e))
        .map(|e| e.seq)
        .collect()
}

pub fn arrivals(
    rx: &mut tokio::sync::broadcast::Receiver<HookEvent>,
    a: &str,
    b: &str,
) -> (usize, usize, usize) {
    let sessions: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .map(|event| event.session_id)
        .collect();
    let of = |session: &str| sessions.iter().filter(|seen| *seen == session).count();
    (of(a), of(b), sessions.len())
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

    assert_eq!(arrivals(&mut rx, &a, &b), (0, 0, 0));
    APPEND_FAULT.with(|slot| slot.set(None));
    let resend = ingress.claude_hook("SessionStart", &a, &fork, Some(&request_id));
    assert_eq!(resend, 202, "resend.status == 202");
    assert_eq!(pending_lines(channel, &b), 1, "Pending line count == 1");
    assert_eq!(
        events(channel).len(),
        before + 1,
        "accepted adds exactly one log line"
    );
    assert_eq!(arrivals(&mut rx, &a, &b), (1, 0, 1));
    let logged = events(channel).len();
    let cached = ingress.claude_hook("SessionStart", &a, &fork, Some(&request_id));
    assert_ne!(cached, 409, "same pin never conflicts (409)");
    assert_eq!(cached, 202, "cached status == 202");
    assert_eq!(events(channel).len(), logged);
    assert_eq!(arrivals(&mut rx, &a, &b), (0, 0, 0));
}

#[test]
fn a_pending_write_failure_is_refused_and_the_same_request_is_acknowledged_once_logged() {
    for fault in ["write", "sync"] {
        check_refused_until_durable(fault);
    }
}

#[test]
fn a_refused_hook_has_no_effect_until_its_resend_is_acknowledged() {
    let ingress = Ingress::new();
    let (channel, tmux) = (7_410, "ingress-effects");
    let (a, b, request_id) = (uuid(), uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    let mut rx = ingress.state.subscribe();
    let clear = ingress.payload(&b, Some("clear"));

    APPEND_FAULT.with(|slot| slot.set(Some("write")));
    assert_eq!(
        ingress.claude_hook("SessionStart", &a, &clear, Some(&request_id)),
        425
    );
    let refused = arrivals(&mut rx, &a, &b);
    assert_eq!(refused, (0, 0, 0), "refused hook reached the broadcast");

    APPEND_FAULT.with(|slot| slot.set(None));
    assert_eq!(
        ingress.claude_hook("SessionStart", &a, &clear, Some(&request_id)),
        202
    );
    let accepted = arrivals(&mut rx, &a, &b);
    assert_eq!(accepted, (1, 0, 1), "accepted hook delivered exactly once");
}

#[test]
fn a_codex_session_switch_is_not_adopted_as_claude() {
    let ingress = Ingress::new();
    let (channel, tmux) = (7_420, "ingress-codex");
    let (a, b) = (uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    ingress.transcript(&b);
    let before = (
        events(channel).len(),
        runtime_binding_for_tmux_session(tmux),
    );
    let uri = format!("/hooks/codex/SessionStart?session_id={a}");
    let (status, _) = ingress.send(&uri, &ingress.payload(&b, Some("clear")), Some(&uuid()));
    assert_eq!(status, 202);
    let after = (
        events(channel).len(),
        runtime_binding_for_tmux_session(tmux),
    );
    assert_eq!(
        after, before,
        "codex hook changed the Claude log or binding"
    );
}

#[test]
fn a_repeat_hook_of_a_recorded_source_waiting_for_its_rotation_is_acknowledged() {
    let ingress = Ingress::new();
    let (channel, tmux) = (7_430, "ingress-repeat");
    let (a, b) = (uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    ingress.transcript(&b);
    APPEND_FAULT.with(|slot| slot.set(Some("write")));
    let clear = ingress.payload(&b, Some("clear"));
    assert_eq!(
        ingress.claude_hook("SessionStart", &a, &clear, Some(&uuid())),
        425
    );
    APPEND_FAULT.with(|slot| slot.set(None));
    retry_deferred_claude_adoptions();
    assert_eq!(deferred_adoption_count(), 1, "B held until A→B settles");
    let logged = events(channel).len();

    let stop = ingress.payload(&b, None);
    assert_eq!(
        ingress.claude_hook("Stop", &a, &stop, Some(&uuid())),
        202,
        "status == 202"
    );
    assert_eq!(events(channel).len(), logged, "repeat adds no record");
}

#[test]
fn a_hook_behind_an_unlogged_front_is_refused_until_its_own_source_is_logged() {
    let ingress = Ingress::new();
    let (channel, tmux) = (7_440, "ingress-behind");
    let (a, b, c, r_id) = (uuid(), uuid(), uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    let (b_path, c_path) = (ingress.transcript(&b), ingress.transcript(&c));
    filetime::set_file_mtime(&b_path, filetime::FileTime::from_unix_time(20, 0)).unwrap();
    filetime::set_file_mtime(&c_path, filetime::FileTime::from_unix_time(30, 0)).unwrap();
    let (front, r) = (
        ingress.payload(&b, Some("clear")),
        // A start of C could not show it is newer than B's hooked move; C's prompt can.
        ingress.payload(&c, None),
    );

    APPEND_FAULT.with(|slot| slot.set(Some("write")));
    assert_eq!(
        ingress.claude_hook("SessionStart", &a, &front, Some(&uuid())),
        425
    );
    let uri = format!("/hooks/claude/UserPromptSubmit?session_id={a}");
    let (status, body) = ingress.send(&uri, &r, Some(&r_id));
    assert_eq!(
        (status, &body["reason"]),
        (425, &json!("NotDurable(QueuedBehind)"))
    );
    assert!(session_lines(channel, &c).is_empty());

    APPEND_FAULT.with(|slot| slot.set(None));
    retry_deferred_claude_adoptions();
    assert_eq!(
        session_lines(channel, &b).len(),
        1,
        "front logged, rotation pending"
    );
    let resend = ingress.claude_hook("UserPromptSubmit", &a, &r, Some(&r_id));
    assert!(
        resend == 425 && session_lines(channel, &c).is_empty(),
        "status == 425 && no R record while the front's rotation is pending (got {resend})"
    );

    assert!(clear_claude_session_rotation(tmux));
    retry_deferred_claude_adoptions();
    assert_eq!(
        ingress.claude_hook("UserPromptSubmit", &a, &r, Some(&r_id)),
        202
    );
    let (b_seq, c_seq) = (session_lines(channel, &b)[0], session_lines(channel, &c)[0]);
    assert!(b_seq < c_seq, "front record precedes R record");
}

#[cfg(test)]
fn ingress_counters_for_tests() -> (u64, u64) {
    (
        UNMAPPED_COMMAND_SESSIONS.load(Ordering::Acquire),
        LEGACY_NOT_DURABLE.load(Ordering::Acquire),
    )
}

#[test]
fn an_unmapped_hook_is_refused_until_the_first_discovery_pass_finishes() {
    let ingress = Ingress::new();
    let (x, y, request_id) = (uuid(), uuid(), uuid());
    let payload = ingress.payload(&y, Some("clear"));
    let before = ingress_counters_for_tests().0;
    set_discovery_pending_for_tests(true);
    let (status, body) = ingress.send(
        &format!("/hooks/claude/SessionStart?session_id={x}"),
        &payload,
        Some(&request_id),
    );
    assert_eq!(status, 425, "first status == 425: {body}");
    mark_boot_discovery_complete();
    let resend = ingress.claude_hook("SessionStart", &x, &payload, Some(&request_id));
    assert_eq!(resend, 202);
    assert_eq!(
        ingress_counters_for_tests().0,
        before + 1,
        "UnmappedCommandSession counted"
    );
}

#[test]
fn a_legacy_hook_that_cannot_be_logged_is_refused_and_counted() {
    let ingress = Ingress::new();
    let (channel, tmux) = (7_450, "ingress-legacy");
    let (a, b) = (uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    let before = ingress_counters_for_tests().1;
    APPEND_FAULT.with(|slot| slot.set(Some("write")));
    let status = ingress.claude_hook("SessionStart", &a, &ingress.payload(&b, Some("fork")), None);
    assert_eq!(status, 425, "legacy status == 425");
    assert_eq!(
        ingress_counters_for_tests().1,
        before + 1,
        "legacy_not_durable == 1"
    );
}

#[test]
fn a_pane_whose_boot_registration_failed_stays_refused_after_discovery() {
    let ingress = Ingress::new();
    let (channel, tmux) = (7_460, "ingress-boot-failure");
    let (a, b, request_id) = (uuid(), uuid(), uuid());
    let a_path = ingress.transcript(&a);
    let mut rx = ingress.state.subscribe();

    // The pass: a live pane with a channel and a launch transcript whose first append fails.
    APPEND_FAULT.with(|slot| slot.set(Some("write")));
    let registered =
        register_rehydrated_tmux_runtime_binding("claude", tmux, channel, claude(&a_path, &a));
    assert!(!registered);
    note_claude_pane_registration(tmux, Some(&a), registered);
    mark_boot_discovery_complete();
    APPEND_FAULT.with(|slot| slot.set(None));

    let clear = ingress.payload(&b, Some("clear"));
    let uri = format!("/hooks/claude/SessionStart?session_id={a}");
    let (status, body) = ingress.send(&uri, &clear, Some(&request_id));
    assert_eq!(status, 425, "failed pane status == 425: {body}");
    assert_eq!(arrivals(&mut rx, &a, &b), (0, 0, 0));
    assert!(events(channel).is_empty());

    let registered =
        register_rehydrated_tmux_runtime_binding("claude", tmux, channel, claude(&a_path, &a));
    assert!(registered);
    note_claude_pane_registration(tmux, Some(&a), registered);
    let resend = ingress.claude_hook("SessionStart", &a, &clear, Some(&request_id));
    assert_eq!(
        resend, 202,
        "the abandoned receipt lets the same id through"
    );
    assert_eq!(pending_lines(channel, &b), 1);
}

#[test]
fn a_poll_over_a_front_that_cannot_be_logged_returns() {
    let ingress = Ingress::new();
    let (channel, tmux) = (7_470, "ingress-poll-returns");
    let (a, b) = (uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    ingress.transcript(&b);
    APPEND_FAULT.with(|slot| slot.set(Some("write")));
    let clear = ingress.payload(&b, Some("clear"));
    assert_eq!(
        ingress.claude_hook("SessionStart", &a, &clear, Some(&uuid())),
        425
    );
    assert_eq!(deferred_adoption_count(), 1);

    // The poll runs where the log still fails; a Hold must end it instead of settling again.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let root = ingress._root.path().to_path_buf();
    std::thread::spawn(move || {
        set_test_root(Some(&root));
        APPEND_FAULT.with(|slot| slot.set(Some("write")));
        retry_deferred_claude_adoptions();
        let _ = done_tx.send(());
    });
    done_rx.recv_timeout(LIVENESS).expect("poll returned");
    assert_eq!(
        deferred_adoption_count(),
        1,
        "the unlogged front stays queued"
    );
}

#[test]
fn discovery_grace_uses_the_production_sixty_second_boundary() {
    let ingress = Ingress::new();
    let (a, b) = (uuid(), uuid());
    let payload = ingress.payload(&b, Some("clear"));
    TEST_DISCOVERY_CLOCK.set((false, Duration::from_secs(60) - Duration::from_nanos(1)));
    assert_eq!(
        ingress.claude_hook("SessionStart", &a, &payload, Some(&uuid())),
        425
    );
    TEST_DISCOVERY_CLOCK.set((false, Duration::from_secs(60)));
    assert_eq!(
        ingress.claude_hook("SessionStart", &a, &payload, Some(&uuid())),
        202
    );
    note_claude_pane_registration("ingress-grace-failure", Some(&a), false);
    assert_eq!(
        ingress.claude_hook("SessionStart", &a, &payload, Some(&uuid())),
        425,
        "grace never clears pane failure"
    );
}

#[test]
fn a_launched_pane_stays_refused_past_the_grace_until_a_pass_lists_tmux() {
    use crate::services::tui_prompt_dedupe::binding_context::*;
    let (_root, _env) = crate::services::tui_prompt_dedupe::binding_context::tests::fixture();
    let ingress = Ingress::new();
    let (tmux, a, b) = (format!("ingress-grace-{}", uuid()), uuid(), uuid());
    let prepared = PreparedIncarnation::prepare("claude", &tmux, Some(7_495), None, false).unwrap();
    let marker = crate::services::session_host::session_temp_path(&tmux, "spawn_nonce");
    fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    fs::write(marker, &prepared.context.execution_nonce).unwrap();
    let encode = |context: BindingContext| {
        let context = CapturedContext::Captured(context.into());
        let observed = Default::default();
        HookBindingEnvelope { context, observed }.encode().unwrap()
    };
    let launched = encode(prepared.context.clone());
    let foreign = encode(BindingContext {
        owner_runtime_root: "/another/runtime".into(),
        ..prepared.context.clone()
    });
    let payload = ingress.payload(&b, Some("clear"));
    let uri = format!("/hooks/claude/SessionStart?session_id={a}");
    let send = |envelope: Option<&str>| {
        let (status, body) = ingress.send_envelope(&uri, &payload, Some(&uuid()), envelope);
        assert!(
            events(7_495).is_empty(),
            "nothing logged for an unmapped pane"
        );
        (status, body["reason"].as_str().map(str::to_owned))
    };
    TEST_DISCOVERY_CLOCK.set((false, Duration::from_secs(61)));
    let restore = Some("Unavailable(RestoreNotReady)".to_owned());
    assert_eq!(send(Some(&launched)), (425, restore), "launched pane");
    assert_eq!(
        send(None).0,
        202,
        "a pane without an envelope keeps the grace"
    );
    assert_eq!(send(Some(&foreign)).0, 202, "another runtime's pane");
    mark_boot_discovery_complete();
    assert_eq!(
        send(Some(&launched)).0,
        202,
        "a pass that listed tmux ends it"
    );
}

#[test]
fn a_legacy_command_alias_is_kept_until_its_mapping_is_ready() {
    let ingress = Ingress::new();
    let (a, h, b, id) = (uuid(), uuid(), uuid(), uuid());
    let (tmux, channel) = ("ingress-old-alias", 7491);
    let path = ingress.pane(tmux, channel, &a);
    register_provider_session("claude", &uuid(), tmux);
    register_provider_session("claude", &h, tmux);
    note_claude_pane_registration(tmux, Some(&a), false);
    reset_state_for_tests();
    let payload = ingress.payload(&b, Some("clear"));
    assert_eq!(
        ingress.claude_hook("SessionStart", &h, &payload, Some(&id)),
        425,
        "old alias status == 425"
    );
    assert!(register_rehydrated_tmux_runtime_binding(
        "claude",
        tmux,
        channel,
        claude(&path, &a)
    ));
    note_claude_pane_registration(tmux, Some(&a), true);
    assert_eq!(
        crate::services::tui_prompt_dedupe::provider_session_for_tmux("claude", tmux).as_deref(),
        Some(h.as_str()),
        "newest legacy command remains the wait key among multiple aliases"
    );
    assert_eq!(
        ingress.claude_hook("SessionStart", &h, &payload, Some(&id)),
        202
    );
    assert_eq!(pending_lines(channel, &b), 1);
}

// With no Herdr pane listed a tmux pane's switch never looks the hold up, so the hook path takes
// no lock it did not take before Herdr existed.
#[test]
fn a_tmux_pane_switch_never_looks_up_the_herdr_hold() {
    use crate::services::tui_prompt_dedupe::{HERDR_HOLD_LOOKUPS, with_empty_herdr_hook_registry};
    let ingress = Ingress::new();
    let (channel, tmux) = (7_430, "ingress-herdr-off");
    let (a, b) = (uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    ingress.transcript(&b);
    let switch = ingress.payload(&b, None);
    let status = with_empty_herdr_hook_registry(|| {
        ingress.claude_hook("UserPromptSubmit", &a, &switch, Some(&uuid()))
    });
    assert_eq!(status, 202);
    let bound = runtime_binding_for_tmux_session(tmux).unwrap().session_id;
    assert_eq!(bound.as_deref(), Some(b.as_str()));
    assert_eq!(HERDR_HOLD_LOOKUPS.with(std::cell::Cell::get), 0);
}

// A Herdr hold follows the execution it names: an unnamed refusal holds no unlisted pane, an older
// execution's refusal or admission leaves the listed one alone, and that one holds until admitted.
#[test]
fn a_herdr_hold_follows_only_the_execution_it_names() {
    use crate::services::tui_prompt_dedupe::{
        admit_herdr_execution, herdr_claim_admission, herdr_execution_listed, herdr_listing,
        install_herdr_execution, release_herdr_execution, withhold_herdr_execution,
    };
    use crate::test_support::wait::{WAIT_CAP, join_within};
    let ingress = Ingress::new();
    let logical = format!("ingress-herdr-hold-{}", uuid());
    let (channel, tmux) = (7_431, logical.as_str());
    let claim_on_another_thread = || {
        let logical = logical.clone();
        let worker = std::thread::spawn(move || {
            let listed = herdr_execution_listed(&logical);
            let admission = herdr_claim_admission(&logical, false).map(|guard| guard.map(drop));
            (listed, admission)
        });
        join_within(worker, WAIT_CAP)
    };
    let (a, b, c, d) = (uuid(), uuid(), uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    let bound = || runtime_binding_for_tmux_session(tmux).unwrap().session_id;
    let switch = |next: &str, id: &str| {
        ingress.transcript(next);
        let payload = ingress.payload(next, None);
        ingress.claude_hook("UserPromptSubmit", &a, &payload, Some(id))
    };
    withhold_herdr_execution(tmux, None);
    assert_eq!(switch(&b, &uuid()), 202);
    assert_eq!(bound().as_deref(), Some(b.as_str()));
    clear_claude_session_rotation(tmux);

    install_herdr_execution(tmux, "n1");
    install_herdr_execution(tmux, "n2");
    assert_eq!(claim_on_another_thread(), (true, Err(())));
    admit_herdr_execution(tmux, "n2");
    assert_eq!(claim_on_another_thread(), (true, Ok(Some(()))));
    release_herdr_execution(tmux, "n1");
    assert_eq!(herdr_listing(tmux), Some(("n2".to_owned(), true)));
    withhold_herdr_execution(tmux, Some("n1"));
    assert_eq!(switch(&c, &uuid()), 202);
    assert_eq!(bound().as_deref(), Some(c.as_str()));
    clear_claude_session_rotation(tmux);

    withhold_herdr_execution(tmux, Some("n2"));
    admit_herdr_execution(tmux, "n1");
    let (id, lines) = (uuid(), events(channel).len());
    assert_eq!(switch(&d, &id), 425);
    withhold_herdr_execution(tmux, None);
    assert_eq!(switch(&d, &id), 425);
    assert_eq!((bound(), events(channel).len()), (Some(c.clone()), lines));
    admit_herdr_execution(tmux, "n2");
    assert_eq!(switch(&d, &id), 202);
    assert_eq!(bound().as_deref(), Some(d.as_str()));
    release_herdr_execution(tmux, "n2");
}

// A refusal that lands while a hook is past its check returns only after that hook commits, so
// no switch follows the refusal's return.
#[test]
fn a_herdr_refusal_waits_for_a_hook_already_past_its_check() {
    use crate::services::tui_prompt_dedupe::{AFTER_CHECK, admit_herdr_execution};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Arc, Mutex};
    let env_guard = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let ingress = Ingress::new();
    let (channel, tmux) = (7_432, "ingress-herdr-race");
    let (a, b, c) = (uuid(), uuid(), uuid());
    ingress.pane(tmux, channel, &a);
    admit_herdr_execution(tmux, "n1");
    let (returned, early) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    let refusal = Arc::new(Mutex::new(None));
    let (done, seen, slot) = (returned.clone(), early.clone(), refusal.clone());
    AFTER_CHECK.with_borrow_mut(|after| {
        *after = Some(Box::new(move || {
            let worker = std::thread::spawn(move || {
                crate::services::tui_prompt_dedupe::withhold_herdr_execution(tmux, Some("n1"));
                done.store(true, SeqCst);
            });
            std::thread::sleep(Duration::from_millis(300));
            seen.store(returned.load(SeqCst), SeqCst);
            *slot.lock().unwrap() = Some(worker);
        }))
    });
    ingress.transcript(&b);
    let payload = ingress.payload(&b, None);
    assert_eq!(
        ingress.claude_hook("UserPromptSubmit", &a, &payload, Some(&uuid())),
        202
    );
    refusal.lock().unwrap().take().unwrap().join().unwrap();
    assert!(
        !early.load(SeqCst),
        "the refusal returned while the hook was committing"
    );
    clear_claude_session_rotation(tmux);
    ingress.transcript(&c);
    let payload = ingress.payload(&c, None);
    assert_eq!(
        ingress.claude_hook("UserPromptSubmit", &a, &payload, Some(&uuid())),
        425
    );
    let bound = runtime_binding_for_tmux_session(tmux).unwrap().session_id;
    assert_eq!(bound.as_deref(), Some(b.as_str()));
    drop(ingress);
    drop(env_guard);
}

#[test]
fn claude_stop_failure_closes_current_turn_once() {
    use crate::services::claude_tui::hook_bundle::statusline::{record_dir, record_path};
    use crate::services::tui_o::shadow::binding_reader::source_id_for;
    use crate::services::tui_o::shadow::{ShadowProvider, SourceBinding};
    use crate::services::tui_o::store::{InitSource, restart_end};
    use crate::services::tui_o::writer::binding::BindingLog;
    use crate::services::tui_o::writer::input_facts::native::Projection;
    use crate::services::tui_o::writer::test_support::{Harness, append, halt, polls, spawn_with};
    use crate::services::tui_prompt_dedupe::binding_context::{
        CapturedContext, HookBindingEnvelope, PreparedIncarnation,
        fixture_after_shared_test_env_lock,
    };
    use same_session_source_tests::{execution, launch, observe};
    use sha2::{Digest, Sha256};
    use std::sync::Arc;

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let _config = fixture_after_shared_test_env_lock();
    let (channel, session) = (8_651_001, uuid());
    let harness = Harness::before_adoption(channel);
    let root = harness._runtime.path().to_path_buf();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        &root,
    );
    crate::config_live_reload::install(crate::config::Config {
        tui_o: Some(Default::default()),
        ..Default::default()
    });
    crate::services::claude_tui::hook_server::install_failed_stop(
        crate::services::tui_o::writer::physical_end::prepare_failure,
    );
    let ingress = Ingress::new();
    let (tmux, previous) = execution(&ingress, channel, &session);
    let owner = ingress.dir.path().parent().map(PathBuf::from);
    let (pane, native) = (Some(channel), Some(session.as_str()));
    let context = PreparedIncarnation::prepare_at("claude", &tmux, pane, native, false, owner)
        .unwrap()
        .context;
    let marker = crate::services::session_host::session_temp_path(&tmux, "spawn_nonce");
    fs::write(marker, &context.execution_nonce).unwrap();
    let mut current = previous.clone();
    current.context = CapturedContext::Captured(context.into());
    launch(&ingress, &tmux, channel, &session);
    let path = ingress.path(&session);
    let mut payload = ingress.payload(&session, None);
    observe(&session, "SessionStart", &payload, &current);
    let source = source_id_for(&session, &path).unwrap();
    let prefix = fs::read(&path).unwrap();
    let harness = harness.initialize(|_| {
        vec![InitSource {
            source_id: source.clone(),
            delivery_start: prefix.len() as u64,
            prefix_hash: hex::encode(Sha256::digest(&prefix)),
        }]
    });
    let pinned = events(channel).last().unwrap().seq;
    harness.channel().set_binding_checkpoint(pinned).unwrap();
    harness.gate.acquired();
    let (stop, task) = ingress.runtime.block_on(async {
        tokio::time::pause();
        spawn_with(
            harness.writer(),
            ShadowProvider::Claude,
            Arc::new(BindingLog),
        )
    });
    let settle = || {
        ingress.runtime.block_on(polls(8));
        harness.port.posts()
    };
    let write = |mut row: Value| {
        row["sessionId"] = json!(session);
        if row["timestamp"].is_null() {
            row["timestamp"] = json!(chrono::Utc::now());
        }
        append(&path, format!("{row}\n").as_bytes());
    };
    let fail = |payload: &Value, id: &str, envelope: &HookBindingEnvelope| {
        let uri = format!("/hooks/claude/StopFailure?session_id={session}");
        let envelope = envelope.encode().unwrap();
        ingress
            .send_envelope(&uri, payload, Some(id), Some(&envelope))
            .0
    };
    let mut posted = Vec::new();
    let mut fanout = ingress.state.subscribe();
    for (turn, (error, raw, cause, action, reset)) in [
        (
            Some("rate_limit"),
            "HTTP 429",
            "계정 사용량 한도에 도달했어요.",
            "다른 계정으로 전환",
            false,
        ),
        (
            Some("model_not_found"),
            "API Error: model unavailable",
            "잠시 모델을 부르지 못했어요. 같은 글을 다시 보내 주세요.",
            "계속되면 `/model`에서 모델을 확인해 주세요.",
            false,
        ),
        (
            Some("authentication_failed"),
            "API Error: invalid credentials",
            "계정 인증에 실패했어요.",
            "다시 로그인",
            false,
        ),
        (
            None,
            "The provider rate limit was reached",
            "계정 사용량 한도에 도달했어요.",
            "다른 계정으로 전환",
            false,
        ),
        (
            None,
            "You've hit your 5-hour limit · resets 3pm (Asia/Seoul)",
            "계정 사용량 한도에 도달했어요.",
            "다른 계정으로 전환",
            true,
        ),
        (None, "HTTP 429", "", "", false),
        (Some("api_error"), "API connection timed out", "", "", false),
    ]
    .into_iter()
    .enumerate()
    {
        let _statusline = reset.then(|| {
            let guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "TMPDIR",
                harness._runtime.path(),
            );
            let records = record_dir();
            fs::create_dir_all(&records).unwrap();
            let record = json!({"session_id": session, "rate_limits": {
                "five_hour": {"used_percentage": 100, "resets_at": 4_102_444_837_i64}}});
            fs::write(record_path(&records, &session), record.to_string()).unwrap();
            guard
        });
        payload["error"] = json!(error);
        while fanout.try_recv().is_ok() {}
        payload["prompt_id"] = json!(format!("id-{turn}"));
        let (id, asked) = (uuid(), chrono::Utc::now());
        if turn == 1 {
            assert_eq!(
                fail(&payload, &id, &current),
                425,
                "{error:?}: no input row"
            );
            let mut unnamed = payload.clone();
            unnamed.as_object_mut().unwrap().remove("prompt_id");
            assert_eq!(
                fail(&unnamed, &uuid(), &current),
                202,
                "{error:?}: unnamed failure is detached"
            );
        }
        write(
            json!({"type": "user", "uuid": format!("prompt-{turn}"), "promptId": format!("id-{turn}"),
            "timestamp": asked, "message": {"role": "user", "content": "question"}}),
        );
        for invalid in [Value::Null, json!(""), json!(" ")] {
            let mut unnamed = payload.clone();
            unnamed["prompt_id"] = invalid;
            assert_eq!(fail(&unnamed, &uuid(), &current), 202);
            assert!(fanout.try_recv().is_err(), "unnamed failure was broadcast");
            assert_eq!(restart_end::read(&root, channel).unwrap().len(), turn);
        }
        let hook_first = turn < 2;
        let refused = hook_first && fail(&payload, &id, &current) == 425;
        assert_eq!(settle(), posted, "{error:?}: the turn still runs");
        let text = raw.to_owned();
        write(json!({"type": "assistant", "uuid": format!("error-{turn}"),
            "isApiErrorMessage": true, "error": error, "message": {"id": format!("m-{turn}"),
            "role": "assistant", "content": [{"type": "text", "text": text}]}}));
        posted.push(text);
        if !hook_first {
            assert_eq!(
                settle(),
                posted,
                "{error:?}: the error text is posted as it is"
            );
            while fanout.try_recv().is_ok() {}
            fail(&payload, &uuid(), &previous);
            assert!(fanout.try_recv().is_err(), "old execution was broadcast");
            assert_eq!(
                settle(),
                posted,
                "{error:?}: a previous execution closes nothing"
            );
        }
        if refused || !hook_first {
            assert_eq!(fail(&payload, &id, &current), 202, "{error:?}");
        }
        if hook_first {
            write(json!({"type": "last-prompt"}));
        }
        let posts = settle();
        assert_eq!(posts.len(), posted.len() + 1, "{error:?}: {posts:?}");
        let footer = posts.last().unwrap();
        assert!(footer.starts_with("-# ⚠️ 오류"), "{footer}");
        assert!(
            footer.contains(cause) && footer.contains(action),
            "{footer}"
        );
        assert_eq!(
            footer
                .lines()
                .filter(|line| line.starts_with("재설정 시각은"))
                .collect::<Vec<_>>(),
            reset
                .then_some("재설정 시각은 2100-01-01 09:00:37 KST입니다.")
                .as_slice(),
        );
        assert_eq!(
            footer.contains("계정 사용량 한도"),
            cause.starts_with("계정 사용량")
        );
        posted = posts;
        while fanout.try_recv().is_ok() {}
        let ends = restart_end::read(&root, channel).unwrap();
        assert_eq!(ends.len(), turn + 1);
        let bytes = fs::read(&path).unwrap();
        let native = Projection::reopen_with_failures(
            SourceBinding {
                channel_id: channel,
                provider: ShadowProvider::Claude,
                source: source.clone(),
            },
            bytes.len() as u64,
            &hex::encode(Sha256::digest(&bytes)),
            ends.iter().map(|end| end.cutoff).collect(),
        );
        assert!(native.unwrap().1.unwrap().idle(), "{error:?}");

        assert_eq!(
            fail(&payload, &uuid(), &current),
            202,
            "{error:?}: resent at once"
        );
        assert!(
            fanout.try_recv().is_err(),
            "duplicate failure was broadcast"
        );
        write(
            json!({"type": "user", "uuid": format!("next-{turn}"), "promptId": format!("next-id-{turn}"),
            "message": {"role": "user", "content": "next question"}}),
        );
        let late = uuid();
        let mut pin = ingress.pins.borrow()[&id].clone();
        pin.2.insert(RELAY_REQUEST_ID_HEADER, late.parse().unwrap());
        ingress.pins.borrow_mut().insert(late.clone(), pin);
        assert_eq!(
            fail(&payload, &late, &current),
            202,
            "{error:?}: resent late"
        );
        assert!(fanout.try_recv().is_err(), "late failure was broadcast");
        let stop_uri = format!("/hooks/claude/Stop?session_id={session}");
        let stop_payload = json!({"session_id": session, "transcript_path": path,
            "prompt_id": payload["prompt_id"], "stop_hook_active": true});
        ingress.send_envelope(
            &stop_uri,
            &stop_payload,
            Some(&uuid()),
            Some(&current.encode().unwrap()),
        );
        assert_eq!(settle(), posted, "{error:?}: the next turn stays open");
        assert_eq!(restart_end::read(&root, channel).unwrap().len(), turn + 1);
        write(
            json!({"type": "assistant", "uuid": format!("answer-{turn}"), "apiBlockIndex": 0,
            "message": {"id": format!("a-{turn}"), "role": "assistant",
            "content": [{"type": "text", "text": "answer"}]}}),
        );
        write(json!({"type": "system", "subtype": "stop_hook_summary"}));
        let posts = settle();
        assert_eq!(posts.len(), posted.len() + 2, "{error:?}: {posts:?}");
        assert!(posts.last().unwrap().starts_with("-# ⏱️"), "{posts:?}");
        posted = posts;
    }
    while fanout.try_recv().is_ok() {}
    let count = restart_end::read(&root, channel).unwrap().len();
    write(json!({"type":"user", "uuid":"unnamed-opener",
        "message":{"role":"user","content":"question without promptId"}}));
    payload["prompt_id"] = json!("old-id");
    assert_eq!(fail(&payload, &uuid(), &current), 425);
    assert!(
        fanout.try_recv().is_err(),
        "failure for a nameless opener was broadcast"
    );
    assert_eq!(restart_end::read(&root, channel).unwrap().len(), count);
    assert_eq!(settle(), posted);
    write(json!({"type":"system","subtype":"turn_duration","durationMs":100}));
    assert_eq!(settle(), posted);
    write(
        json!({"type":"user","uuid":"before-steer","promptId":"before-steer",
        "message":{"role":"user","content":"first question"}}),
    );
    payload["prompt_id"] = json!("before-steer");
    payload["error"] = json!("rate_limit");
    assert_eq!(fail(&payload, &uuid(), &current), 202);
    assert_eq!(restart_end::read(&root, channel).unwrap().len(), count + 1);
    write(
        json!({"type":"user","uuid":"after-steer","promptId":"after-steer",
        "message":{"role":"user","content":"next question"}}),
    );
    write(
        json!({"type":"assistant","uuid":"steer-error","isApiErrorMessage":true,
        "error":"model_not_found","message":{"role":"assistant",
        "content":[{"type":"text","text":"API Error: next model unavailable"}]}}),
    );
    posted.push("API Error: next model unavailable".to_owned());
    assert_eq!(
        settle(),
        posted,
        "a prior root proof cannot close the newer prompt"
    );
    let bytes = fs::read(&path).unwrap();
    let ends = restart_end::read(&root, channel).unwrap();
    let native = Projection::reopen_with_failures(
        SourceBinding {
            channel_id: channel,
            provider: ShadowProvider::Claude,
            source: source.clone(),
        },
        bytes.len() as u64,
        &hex::encode(Sha256::digest(&bytes)),
        ends.iter().map(|end| end.cutoff).collect(),
    );
    assert!(!native.unwrap().1.unwrap().idle());
    payload["prompt_id"] = json!("after-steer");
    payload["error"] = json!("model_not_found");
    assert_eq!(fail(&payload, &uuid(), &current), 202);
    let posts = settle();
    assert_eq!(posts.len(), posted.len() + 1);
    assert!(posts.last().unwrap().contains("/model"));
    assert_eq!(restart_end::read(&root, channel).unwrap().len(), count + 2);
    assert_eq!(harness.alarms.taken(), []);
    ingress.runtime.block_on(halt(stop, task));
}

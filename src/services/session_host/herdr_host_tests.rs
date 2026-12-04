#![cfg(unix)]

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;

use serde_json::{Value, json};

use super::*;

use crate::services::session_host::herdr::contract::{
    HerdrTransportError, ServerWitness, Witnessed,
};
use crate::services::session_host::herdr::model::{HerdrReply, HerdrResult};
use crate::services::session_host::herdr::observe::RestoreUnverified;
use crate::services::session_host::herdr::provenance::StartIdentity;

const PANE: &str = "w1-1";

// Replies are schema-shaped (protocol 22, schema_version 1) JSON bodies.
enum Scripted {
    Result(Value),
    Error(&'static str),
    WrongId,
    Fail(HerdrTransportError),
}

/// The request a step expects and the reply it gives; any other request fails.
type Step = (HerdrRequest, Scripted);

#[derive(Default)]
struct FakeTransport {
    script: Mutex<VecDeque<Step>>,
    calls: Mutex<Vec<HerdrCall>>,
    /// The server each call's connection reaches, in order; once empty, `serving()`.
    reached: Mutex<VecDeque<Witnessed>>,
    /// E7 readings in order; once empty, Off naming `serving()`.
    restore: Mutex<VecDeque<RestoreResume>>,
}

/// The server a fake connection reaches unless a test scripts another.
fn serving() -> ServerWitness {
    ServerWitness {
        socket: "/tmp/h.sock".into(),
        pid: 4,
        start: StartIdentity::Darwin {
            seconds: 1_000,
            micros: 0,
        },
    }
}

impl HerdrTransport for FakeTransport {
    fn call(&self, call: &HerdrCall) -> (contract::HerdrOutcome, Witnessed) {
        self.calls.lock().unwrap().push(call.clone());
        (self.reply(call), self.reach())
    }

    fn call_with_witness(
        &self,
        call: &HerdrCall,
        expected: &ServerWitness,
    ) -> contract::HerdrOutcome {
        let reached = self.reach();
        if reached.as_ref() != Ok(expected) {
            return Err(HerdrTransportError::NotSent(format!("{reached:?}")));
        }
        self.calls.lock().unwrap().push(call.clone());
        self.reply(call)
    }
}

fn scripted_restore(transport: &FakeTransport, _endpoint: &HerdrEndpoint) -> RestoreResume {
    let next = transport.restore.lock().unwrap().pop_front();
    next.unwrap_or(RestoreResume::Off { witness: serving() })
}

impl FakeTransport {
    fn reach(&self) -> Witnessed {
        let next = self.reached.lock().unwrap().pop_front();
        next.unwrap_or_else(|| Ok(serving()))
    }

    fn reply(&self, call: &HerdrCall) -> contract::HerdrOutcome {
        let next = self.script.lock().unwrap().pop_front();
        let (expected, reply) = next.expect("fake transport called more often than scripted");
        assert_eq!(call.request, expected, "fake transport request mismatch");
        let body = match reply {
            Scripted::Fail(error) => return Err(error),
            Scripted::Result(result) => json!({"id": call.id, "result": result}),
            Scripted::WrongId => json!({"id": "other", "result": {"type": "ok"}}),
            Scripted::Error(code) => {
                json!({"id": call.id, "error": {"code": code, "message": "boom"}})
            }
        };
        Ok(serde_json::from_value::<HerdrReply>(body).expect("fixture matches the schema"))
    }
}

fn fake(script: Vec<Step>, reached: Vec<Witnessed>) -> HerdrHost<FakeTransport> {
    let endpoint = HerdrEndpoint::new("mac-mini", "pilot", Path::new("/tmp/h.sock"), "adk")
        .expect("valid endpoint");
    let transport = FakeTransport {
        script: Mutex::new(script.into()),
        reached: Mutex::new(reached.into()),
        ..FakeTransport::default()
    };
    HerdrHost::new(endpoint, transport).with_restore_reader(scripted_restore)
}

fn host(script: Vec<Step>) -> HerdrHost<FakeTransport> {
    fake(script, Vec::new())
}

fn calls(host: &HerdrHost<FakeTransport>) -> Vec<HerdrCall> {
    host.transport.calls.lock().unwrap().clone()
}

fn snapshot_call() -> HerdrRequest {
    HerdrRequest::SessionSnapshot {}
}

fn send_call(text: &str) -> HerdrRequest {
    HerdrRequest::PaneSendText {
        pane_id: PANE.into(),
        text: text.into(),
    }
}

fn pane_info(pane_id: &str) -> Value {
    json!({
        "pane_id": pane_id, "terminal_id": "t1", "workspace_id": "w1", "tab_id": "w1:1",
        "focused": false, "agent_status": "idle", "revision": 7,
        "cwd": "/work", "foreground_cwd": "/work/sub"
    })
}

fn snapshot(protocol: u32, panes: &[&str]) -> Scripted {
    let panes: Vec<Value> = panes.iter().map(|pane| pane_info(pane)).collect();
    Scripted::Result(json!({"type": "session_snapshot", "snapshot": {
        "version": "0.9.x", "protocol": protocol, "workspaces": [], "tabs": [],
        "panes": panes, "layouts": [], "agents": []
    }}))
}

fn process_info(pane_id: &str, shell_pid: Value) -> Scripted {
    Scripted::Result(json!({"type": "pane_process_info", "process_info": {
        "pane_id": pane_id, "shell_pid": shell_pid, "foreground_process_group_id": 5151,
        "foreground_processes": [{"pid": 6161, "name": "claude"}], "tty": "/dev/ttys001"
    }}))
}

fn read(source: &str, truncated: bool) -> Scripted {
    Scripted::Result(json!({"type": "pane_read", "read": {
        "pane_id": PANE, "workspace_id": "w1", "tab_id": "w1:1", "source": source,
        "format": "text", "text": "screen", "revision": 3, "truncated": truncated
    }}))
}

fn ok() -> Scripted {
    Scripted::Result(json!({"type": "ok"}))
}

fn not_sent() -> Scripted {
    Scripted::Fail(HerdrTransportError::NotSent("connect refused".into()))
}

fn after_write() -> Scripted {
    Scripted::Fail(HerdrTransportError::AfterWrite("eof after write".into()))
}

fn pane() -> HostSessionRef<'static> {
    HostSessionRef::herdr_pane(PANE)
}

#[test]
fn herdr_probe_failures_never_read_as_missing_or_dead() {
    let failures: Vec<fn() -> Scripted> = vec![
        not_sent,
        after_write,
        || Scripted::Error("pane_not_found"),
        || Scripted::WrongId,
        || snapshot(21, &[]),
        ok,
    ];
    for failure in failures {
        let probe = host(vec![(snapshot_call(), failure())]);
        assert_eq!(
            probe.presence(pane()),
            HostPresence::ProbeFailed,
            "ProbeFailed must never read as Missing"
        );
        let probe = host(vec![(snapshot_call(), failure())]);
        assert_eq!(
            probe.liveness(pane()),
            HostLiveness::ProbeError,
            "a failed probe must never read as dead"
        );
    }
}

#[test]
fn herdr_send_text_keeps_ambiguous_outcomes_indeterminate() {
    let herdr = host(vec![(send_call("안녕\n"), ok())]);
    assert_eq!(
        herdr.send_text(pane(), "안녕\n"),
        Ok(HostMutation::Confirmed)
    );
    let refused = host(vec![(send_call("x"), not_sent())]);
    assert_eq!(
        refused.send_text(pane(), "x"),
        Err(HostError::Transport("connect refused".into()))
    );
    let ambiguous: Vec<fn() -> Scripted> = vec![
        after_write,
        || Scripted::Error("internal"),
        || Scripted::WrongId,
        || snapshot(22, &[]),
    ];
    for outcome in ambiguous {
        let herdr = host(vec![(send_call("x"), outcome())]);
        assert!(
            matches!(
                herdr.send_text(pane(), "x"),
                Ok(HostMutation::Indeterminate(_))
            ),
            "a possibly delivered input must stay Indeterminate"
        );
        assert_eq!(calls(&herdr).len(), 1, "no automatic resend");
    }
}

/// Text, Enter, draft clear (C-e, C-u), cancel (Escape, interrupt), paste and a command line.
fn every_input(herdr: &HerdrHost<FakeTransport>) -> Vec<Result<HostMutation, HostError>> {
    let mut outcomes = vec![herdr.send_text(pane(), "x")];
    for keys in [&["Enter"][..], &["C-e", "C-u"], &["Escape"]] {
        outcomes.push(herdr.send_keys(pane(), keys));
    }
    outcomes.push(herdr.interrupt(pane()));
    outcomes.push(herdr.send_paste(pane(), "x"));
    outcomes.push(herdr.send_line(pane(), "/clear"));
    outcomes
}

fn restore_refused() -> Result<HostMutation, HostError> {
    Ok(HostMutation::Refused(HostRefusal::Precondition(
        RESTORE_RESUME_NOT_OFF.into(),
    )))
}

#[test]
fn herdr_production_restore_reader_refuses_every_input_before_any_call() {
    let endpoint = HerdrEndpoint::new("mac-mini", "pilot", Path::new("/tmp/h.sock"), "adk")
        .expect("valid endpoint");
    let herdr = HerdrHost::new(endpoint, FakeTransport::default());
    for outcome in every_input(&herdr) {
        assert_eq!(
            outcome,
            restore_refused(),
            "no effective-config read exists"
        );
    }
    assert!(
        calls(&herdr).is_empty(),
        "an unverified server gets no input"
    );
}

#[test]
fn herdr_input_needs_a_fresh_off_reading_naming_the_server_that_gets_it() {
    let with_readings = |readings: Vec<RestoreResume>| {
        let herdr = host(vec![(send_call("x"), ok())]);
        *herdr.transport.restore.lock().unwrap() = readings.into();
        herdr
    };
    for reading in [
        RestoreResume::On,
        RestoreResume::Unverified(RestoreUnverified::NoPeer),
    ] {
        let herdr = with_readings(vec![reading.clone(); 8]);
        for outcome in every_input(&herdr) {
            assert_eq!(outcome, restore_refused(), "{reading:?}");
        }
        assert!(calls(&herdr).is_empty(), "{reading:?}");
    }

    let off = RestoreResume::Off { witness: serving() };
    let herdr = with_readings(vec![
        off.clone(),
        RestoreResume::Unverified(RestoreUnverified::NoPeer),
    ]);
    assert_eq!(herdr.send_text(pane(), "x"), Ok(HostMutation::Confirmed));
    assert_eq!(
        herdr.send_text(pane(), "x"),
        restore_refused(),
        "an earlier Off is not reused"
    );
    assert_eq!(calls(&herdr).len(), 1);

    let replaced = ServerWitness {
        pid: 5,
        ..serving()
    };
    let herdr = with_readings(vec![off]);
    *herdr.transport.reached.lock().unwrap() = vec![Ok(replaced)].into();
    assert!(
        matches!(herdr.send_text(pane(), "x"), Err(HostError::Transport(_))),
        "a reading of the replaced server admits nothing on the new one"
    );
    assert!(calls(&herdr).is_empty());
}

#[test]
fn herdr_endpoint_requires_every_field_and_an_absolute_socket() {
    let socket = Path::new("/tmp/h.sock");
    for (node, key, path, session) in [
        ("", "pilot", socket, "adk"),
        ("mac", " ", socket, "adk"),
        ("mac", "pilot", socket, ""),
        ("mac", "pilot", Path::new(""), "adk"),
        ("mac", "pilot", Path::new("h.sock"), "adk"),
    ] {
        assert_eq!(
            HerdrEndpoint::new(node, key, path, session),
            Err(HostError::Unsupported(HostKind::Herdr, ENDPOINT_MISSING)),
            "an incomplete endpoint must fail, never pick a default socket"
        );
    }
    let endpoint = HerdrEndpoint::new("mac", "pilot", socket, "adk").unwrap();
    let herdr = HerdrHost::new(endpoint.clone(), FakeTransport::default());
    assert_eq!(herdr.endpoint, endpoint);
    assert_eq!(
        (endpoint.herdr_session(), endpoint.socket_path()),
        ("adk", socket)
    );
}

#[test]
fn herdr_reply_needs_exactly_one_of_result_or_error() {
    let parse = |body| serde_json::from_value::<HerdrReply>(body);
    assert!(parse(json!({"id": "a"})).is_err());
    assert!(
        parse(json!({"id": "a", "result": {"type": "ok"}, "error": {"code": "c", "message": "m"}}))
            .is_err()
    );
    assert!(parse(json!({"id": "a", "result": {"type": "session_snapshot"}})).is_err());
    assert!(
        parse(json!({"id": "a", "result": {"type": "pong", "version": "v"}})).is_err(),
        "a pong without protocol must not parse"
    );
    let other = parse(json!({"id": "a", "result": {"type": "tab_list", "tabs": []}}));
    assert!(matches!(
        other,
        Ok(HerdrReply {
            body: Ok(HerdrResult::Other),
            ..
        })
    ));
}

/// Herdr content from an owner on another host, or from a thread without the owner holding the
/// pane, is refused before any call; the holding owner's own write still goes out once.
#[test]
fn herdr_content_fails_closed_outside_the_owner_that_holds_the_pane() {
    use crate::services::claude_tui::owner_input::with_scope;
    // A pane no other test's owner holds, so parallel owners never share this lease.
    let own = || HostSessionRef::herdr_pane("a4b-own");
    let scope = |host: &str, run: &mut dyn FnMut()| {
        let target =
            json!({"host": host, "owner": "a4b", "root": "/a4b", "execution_nonce": "a4b"});
        with_scope(
            "claude".into(),
            target,
            742703,
            std::sync::Arc::new(|_| Ok(())),
            std::sync::Arc::new(|_, _| Ok(())),
            std::sync::Arc::new(|_| Ok(())),
            run,
        )
    };
    let fenced = || {
        Ok(HostMutation::Refused(HostRefusal::Precondition(
            "owner_content_fence".into(),
        )))
    };
    let silent = host(Vec::new());
    scope("tmux", &mut || {
        assert_eq!(silent.send_text(own(), "x"), fenced());
        assert_eq!(silent.send_paste(own(), "x"), fenced());
        assert_eq!(silent.send_line(own(), "x"), fenced());
    });
    assert!(calls(&silent).is_empty());

    let own_call = HerdrRequest::PaneSendText {
        pane_id: "a4b-own".into(),
        text: "own".into(),
    };
    let herdr = std::sync::Arc::new(host(vec![(own_call, ok())]));
    let other = herdr.clone();
    scope("herdr", &mut || {
        assert_eq!(herdr.send_text(own(), "own"), Ok(HostMutation::Confirmed));
        let other = other.clone();
        let spawned = std::thread::spawn(move || {
            [
                other.send_text(own(), "x"),
                other.send_paste(own(), "x"),
                other.send_line(own(), "x"),
            ]
        });
        for refused in spawned.join().unwrap() {
            assert_eq!(refused, fenced());
        }
    });
    assert_eq!(calls(&herdr).len(), 1);
}

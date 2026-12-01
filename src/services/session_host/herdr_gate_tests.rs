//! The Herdr input executor from its real entry points: a real socket transport against an
//! in-process server that, like Herdr, answers the one request a connection carries and closes.
#![cfg(unix)]

#[path = "herdr_gate/enter_readmit_tests.rs"]
mod enter_readmit_tests;
#[path = "herdr_gate/notice_fence_tests.rs"]
mod notice_fence_tests;

use std::path::PathBuf;
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};

use super::herdr_termination_rig::{
    LOGICAL, LiveTerminateSwitch, ScriptedOs, TERMINATE_TEST_CHILD, input_hold_active as held,
    off_where_dialled, row, start, stored,
};
use super::herdr_termination_rig_socket::{PANE, PROVIDER, SHELL, Server, serve};
use crate::config::TestRuntimeRootGuard;
use crate::db::dispatched_sessions::hosted_execution::{HostedState, ProcessStamp};
use crate::services::claude_tui::host_input::{
    self, HerdrInput, HostCapture, HostInputOutcome, InputRefusal, InputRun, InputTarget,
    InputTransport, LegacyTmuxGate, SpyGuard, SpyState, StopCause, classify, run_plan,
};
use crate::services::claude_tui::hosting::FollowupHost;
use crate::services::claude_tui::input::TuiInputAction;
use crate::services::herdr_admission::{self, Admission};
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::session_host::herdr_for_test::pane_probe::test_support::{
    FakeOs, NONCE, context, env_naming,
};
use crate::services::session_host::herdr_for_test::provenance::{ProcessStart, StartIdentity};
use crate::services::session_host::herdr_for_test::transport::{
    HerdrSocketConfig, HerdrSocketTransport, PeerReader,
};
use crate::services::session_host::herdr_for_test::wire::{LineJsonFraming, MAX_FRAME_BYTES};
use crate::services::session_host::herdr_gate::HerdrGateRefusal;

use crate::services::session_host::herdr_for_test::contract::{
    self, CloseEffect, HerdrTransport, ServerWitness,
};
use crate::services::session_host::herdr_for_test::model::{
    HerdrCall, HerdrEndpoint, HerdrRequest,
};
use crate::services::session_host::herdr_for_test::observe::{RestoreResume, RestoreUnverified};
use crate::services::session_host::herdr_for_test::pane_probe::ProcessOs;
use crate::services::session_host::herdr_gate_for_test::*;
use crate::services::session_host::herdr_registry_for_test::{
    self as herdr_registry, HerdrRegistry,
};
use crate::services::session_host::{HostKey, HostMutation, HostPresence, HostRefusal};
use crate::services::session_host::{
    HostKind, HostSessionRef, ResolvedSessionTarget, SessionTargetInput, TargetHost, TargetSource,
    host_for,
};

/// The pid every dial reaches unless a test scripts another server.
const SERVER: u32 = 7;

/// The server pid each dial reaches, in dial order; the last one repeats.
fn peers(pids: Vec<u32>) -> PeerReader {
    let pids = Mutex::new(pids);
    Box::new(move |_stream| {
        let mut pids = pids.lock().unwrap();
        let pid = if pids.len() > 1 {
            pids.remove(0)
        } else {
            pids[0]
        };
        Ok((pid, start(1_000)))
    })
}

fn endpoint(server: &Server) -> HerdrEndpoint {
    HerdrEndpoint::new_for_test("mac-mini", "mini", &server.path, "agentdesk")
        .and_then(|endpoint| endpoint.with_herdr_home_for_test(std::path::Path::new("/adk/herdr")))
        .unwrap()
}

fn transport(server: &Server, pids: Vec<u32>) -> Arc<dyn HerdrTransport> {
    let timeout = Duration::from_millis(500);
    transport_with(server, peers(pids), timeout, timeout)
}

fn transport_with(
    server: &Server,
    peers: PeerReader,
    io_timeout: Duration,
    read_deadline: Duration,
) -> Arc<dyn HerdrTransport> {
    let config = HerdrSocketConfig {
        io_timeout,
        read_deadline,
        retry_backoff: Duration::from_millis(50),
        max_frame_bytes: MAX_FRAME_BYTES,
    };
    let socket = HerdrSocketTransport::new_for_test(&endpoint(server), config, LineJsonFraming);
    Arc::new(socket.with_peer_reader(peers))
}

type Restore = fn(&dyn HerdrTransport, &HerdrEndpoint) -> RestoreResume;

/// E7 that names another server than the one the pane readings come from.
fn off_elsewhere(_: &dyn HerdrTransport, endpoint: &HerdrEndpoint) -> RestoreResume {
    let witness = ServerWitness {
        socket: endpoint.socket_path_for_test().to_path_buf(),
        pid: 99,
        start: start(1_000).identity,
    };
    RestoreResume::Off { witness }
}

fn audited_version(transport: &dyn HerdrTransport, _: &HerdrEndpoint) -> RestoreResume {
    match transport.hello() {
        Ok(hello)
            if crate::services::session_host::herdr_for_test::model::supported_herdr_server(
                &hello.version,
                hello.protocol,
            ) =>
        {
            RestoreResume::Off {
                witness: hello.witness,
            }
        }
        Ok(_) => RestoreResume::Unverified(RestoreUnverified::VersionNotVerified),
        Err(why) => RestoreResume::Unverified(why),
    }
}

fn not_canonical(_: &dyn HerdrTransport, _: &HerdrEndpoint) -> RestoreResume {
    RestoreResume::Unverified(RestoreUnverified::ConfigNotCanonical)
}

fn resolved(pane: &str) -> ResolvedSessionTarget {
    ResolvedSessionTarget {
        input: SessionTargetInput::RawName("AgentDesk-claude-herdr".into()),
        session_key: None,
        host: TargetHost::Known {
            kind: HostKind::Herdr,
            source: TargetSource::SessionRecord,
            name: pane.into(),
        },
    }
}

/// A test runtime root holding the launch context and a Herdr `.host_kind` marker, admission
/// open, and the server.
struct Rig {
    server: Server,
    context: PathBuf,
    _admission: herdr_admission::ForcedAdmission,
    _root: TestRuntimeRootGuard,
}

fn rig() -> Rig {
    let root = TestRuntimeRootGuard::new();
    std::fs::write(marker_path(), "herdr").unwrap();
    let stop_file = std::env::temp_dir().join(format!("adk-hg-none-{}", uuid::Uuid::new_v4()));
    Rig {
        server: serve(),
        context: context(NONCE),
        _admission: herdr_admission::force_for_test(Admission::new(true, Some(stop_file))),
        _root: root,
    }
}

type Os = fn(&Rig) -> Arc<dyn ProcessOs>;

fn marker_path() -> String {
    crate::services::tmux_common::session_temp_path(LOGICAL, "host_kind")
}

/// The launch's own provider: its environment names this execution's context.
fn launched_os(rig: &Rig) -> Arc<dyn ProcessOs> {
    Arc::new(FakeOs::launched(env_naming(&rig.context)))
}

fn replaced_provider(rig: &Rig) -> Arc<dyn ProcessOs> {
    let os = FakeOs::launched(env_naming(&rig.context));
    Arc::new(os.starting(PROVIDER, &[start(1_005)]))
}

fn replaced_root(rig: &Rig) -> Arc<dyn ProcessOs> {
    let os = FakeOs::launched(env_naming(&rig.context));
    Arc::new(os.starting(SHELL, &[start(9)]))
}

struct MissingProviderStamp(FakeOs);

impl ProcessOs for MissingProviderStamp {
    fn parent(&self, pid: u32) -> Result<u32, RestoreUnverified> {
        self.0.parent(pid)
    }
    fn start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        if pid == PROVIDER {
            Err(RestoreUnverified::ProcessUnreadable)
        } else {
            self.0.start(pid)
        }
    }
    fn environ(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        self.0.environ(pid)
    }
    fn exec_path(&self, pid: u32) -> Option<String> {
        self.0.exec_path(pid)
    }
}

fn missing_provider_stamp(rig: &Rig) -> Arc<dyn ProcessOs> {
    Arc::new(MissingProviderStamp(FakeOs::launched(env_naming(
        &rig.context,
    ))))
}

fn other_nonce(_: &Rig) -> Arc<dyn ProcessOs> {
    let other = context("fedcba9876543210fedcba9876543210");
    Arc::new(FakeOs::launched(env_naming(&other)))
}

fn registry(rig: &Rig, pids: Vec<u32>) -> HerdrRegistry {
    HerdrRegistry::with_transport(endpoint(&rig.server), transport(&rig.server, pids))
}

/// The production chain: this node's registry, the row's execution, then the input target.
fn hosted_target(
    rig: &Rig,
    pids: Vec<u32>,
    restore: Restore,
    os: Arc<dyn ProcessOs>,
) -> InputTarget {
    let _registry = herdr_registry::force_for_test(registry(rig, pids).with_reads((restore, os)));
    let stored = stored(&rig.server, HostedState::Bound);
    InputTarget::from_hosted_target_for_test(&resolved(PANE), &stored)
}

fn herdr(target: &InputTarget) -> &HerdrTarget {
    match target {
        InputTarget::Herdr(herdr) => herdr,
        other => panic!("not a Herdr target: {other:?}"),
    }
}

fn run(target: &InputTarget, actions: &[TuiInputAction]) -> InputRun {
    host_input::run_herdr(herdr(target), actions, None)
}

// A prompt reaches a Herdr pane as one bracketed paste and an Enter, each on a connection of
// its own to the server E7 named, with no byte after any reply.
#[test]
fn herdr_plan_pastes_once_bracketed_then_enter_each_on_its_own_connection() {
    let rig = rig();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let plan = [
        TuiInputAction::PasteBuffer("첫 줄\n둘째 줄".into()),
        TuiInputAction::Enter,
    ];
    assert_eq!(run(&target, &plan), InputRun::Applied);
    assert_eq!(
        rig.server.sends(),
        [
            json!({"pane_id": PANE, "text": "\u{1b}[200~첫 줄\n둘째 줄\u{1b}[201~"}),
            json!({"pane_id": PANE, "keys": ["enter"]}),
        ]
    );
    let conns = rig.server.conns();
    assert!(
        conns.iter().all(|seen| seen.after_reply == 0),
        "one request per connection: {conns:?}"
    );
}

// The server behind the socket changed between the gate and the write: that connection
// carries 0 bytes and nothing follows.
#[test]
fn a_server_changed_after_the_gate_gets_no_byte() {
    let rig = rig();
    // E7 and the three pane readings reach server 7; the write's connection reaches 8.
    let pids = vec![SERVER, SERVER, SERVER, SERVER, 8];
    let target = hosted_target(&rig, pids, off_where_dialled, launched_os(&rig));
    let stopped = run(
        &target,
        &[TuiInputAction::Literal("x".into()), TuiInputAction::Enter],
    );
    assert!(
        matches!(&stopped, InputRun::Indeterminate { confirmed: 0, cause: StopCause::Send(e) } if e.contains("server changed")),
        "{stopped:?}"
    );
    assert!(rig.server.sends().is_empty());
    let write = rig.server.conns().last().cloned().unwrap();
    assert!(
        write.request.is_none() && write.after_reply == 0,
        "{write:?}"
    );
}

// Every gate check refuses before any write, with its own typed reason.
#[test]
fn a_failed_gate_check_writes_nothing_and_names_why() {
    use HerdrGateRefusal as Why;
    let cases: [(Restore, Os, Why); 4] = [
        (off_where_dialled, replaced_provider, Why::ProviderReplaced),
        (off_where_dialled, other_nonce, Why::OtherNonce),
        (off_elsewhere, launched_os, Why::ServerChanged),
        (
            not_canonical,
            launched_os,
            Why::RestoreUnverified(RestoreUnverified::ConfigNotCanonical),
        ),
    ];
    for (restore, os, why) in cases {
        let rig = rig();
        let target = hosted_target(&rig, vec![SERVER], restore, os(&rig));
        let plan = [TuiInputAction::Literal("x".into()), TuiInputAction::Enter];
        assert_eq!(
            run(&target, &plan),
            InputRun::Refused(InputRefusal::Herdr(why))
        );
        assert!(rig.server.sends().is_empty(), "{why:?}");
    }
}

// A `.host_kind` marker naming another host, or no readable host, refuses input and cancel
// keys alike with nothing written; the same target writes once the marker names Herdr again.
#[test]
fn a_marker_not_naming_herdr_refuses_every_write() {
    use HerdrGateRefusal as Why;
    let rig = rig();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let set = |marker: Option<&str>| {
        let path = marker_path();
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&path);
        match marker {
            Some("<dir>") => std::fs::create_dir(&path).unwrap(),
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => {}
        }
    };
    let cases = [
        (Some("tmux"), Why::MarkerOtherHost),
        (Some("zellij"), Why::MarkerUnverified),
        (None, Why::MarkerUnverified),
        (Some("<dir>"), Why::MarkerUnverified),
    ];
    for (marker, why) in cases {
        set(marker);
        for plan in [
            &[TuiInputAction::Literal("x".into()), TuiInputAction::Enter][..],
            &[TuiInputAction::Escape][..],
        ] {
            let refused = InputRun::Refused(InputRefusal::Herdr(why));
            assert_eq!(run(&target, plan), refused, "{marker:?}");
        }
        assert!(rig.server.sends().is_empty(), "{marker:?}");
    }
    set(Some("herdr"));
    assert_eq!(run(&target, &[TuiInputAction::Escape]), InputRun::Applied);
    assert_eq!(rig.server.sends().len(), 1);
}

// With admission stopped no input goes out, yet a cancel key still does, after E7 and the pane.
#[test]
fn stopped_admission_refuses_input_but_lets_a_cancel_key_through() {
    let rig = rig();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let _off = herdr_admission::force_for_test(Admission::new(false, None));
    let stopped =
        HerdrGateRefusal::AdmissionStopped(crate::services::herdr_admission::StopCause::Env);
    assert_eq!(
        run(&target, &[TuiInputAction::Literal("x".into())]),
        InputRun::Refused(InputRefusal::Herdr(stopped))
    );
    assert!(rig.server.sends().is_empty());
    assert_eq!(run(&target, &[TuiInputAction::Escape]), InputRun::Applied);
    assert_eq!(
        rig.server.sends(),
        [json!({"pane_id": PANE, "keys": ["esc"]})]
    );

    // The cancel key is still refused once the pane no longer runs the stored execution.
    let root_gone = hosted_target(&rig, vec![SERVER], off_where_dialled, replaced_root(&rig));
    assert_eq!(
        run(&root_gone, &[TuiInputAction::Escape]),
        InputRun::Refused(InputRefusal::Herdr(HerdrGateRefusal::RootReplaced))
    );
    assert_eq!(rig.server.sends().len(), 1, "no second cancel");
}

/// A transport no refused target may touch.
struct Untouched;

impl InputTransport for Untouched {
    fn send_literal(&mut self, _: &str, _: &str) -> Result<Output, String> {
        panic!("refused target sent a literal")
    }
    fn load_buffer(&mut self, _: &str, _: &str) -> Result<Output, String> {
        panic!("refused target loaded a buffer")
    }
    fn paste_buffer(&mut self, _: &str, _: &str, _: bool) -> Result<Output, String> {
        panic!("refused target pasted")
    }
    fn send_keys(&mut self, _: &str, _: &[HostKey]) -> Result<Output, String> {
        panic!("refused target sent keys")
    }
    fn capture(&mut self, _: &str, _: i32) -> Option<String> {
        panic!("refused target captured")
    }
    fn pane_alive(&mut self, _: &str) -> bool {
        panic!("refused target probed")
    }
    fn present(&mut self, _: &str) -> bool {
        panic!("refused target probed")
    }
    fn retire(&mut self, _: &str, _: &str, _: &str) {
        panic!("refused target retired")
    }
}

// Only a registered endpoint of this node holding the row's execution makes a target; any
// other pane is refused and no connection is made.
#[test]
fn only_a_registered_local_endpoint_makes_a_herdr_target() {
    let rig = rig();
    let bound = stored(&rig.server, HostedState::Bound);
    let unsupported = InputRefusal::Unsupported(HostKind::Herdr);
    let mut foreign = bound.clone();
    foreign.location.as_mut().unwrap().execution_node = "mac-book".into();
    let mut other_key = bound.clone();
    other_key.location.as_mut().unwrap().endpoint_config_key = "book".into();
    let mut unproven = bound.clone();
    unproven.expected = None;
    let cases = [
        (resolved(PANE), foreign, unsupported),
        (resolved(PANE), other_key, unsupported),
        (
            resolved(PANE),
            stored(&rig.server, HostedState::Retired),
            unsupported,
        ),
        (resolved(PANE), unproven, unsupported),
        (resolved("w1-9"), bound.clone(), InputRefusal::Conflict),
    ];
    let forced = herdr_registry::force_for_test(registry(&rig, vec![SERVER]));
    for (resolved, stored, refusal) in cases {
        let target = InputTarget::from_hosted_target_for_test(&resolved, &stored);
        assert_eq!(target, InputTarget::Refused(refusal), "{stored:?}");
        let plan = [TuiInputAction::Escape, TuiInputAction::Enter];
        let ran = run_plan(&target, &LegacyTmuxGate, &mut Untouched, &plan, None);
        assert_eq!(ran, InputRun::Refused(refusal));
    }
    // A Herdr pane that reads missing is never handed to recreation.
    let target = InputTarget::from_hosted_target_for_test(&resolved(PANE), &bound);
    assert!(matches!(target, InputTarget::Herdr(_)));
    let outcome = classify(&target, SessionLiveness::Missing, &HostCapture::Unavailable);
    assert!(!outcome.allows_recreate_for_test(), "{outcome:?}");
    drop(forced);
    assert_eq!(
        InputTarget::from_hosted_target_for_test(&resolved(PANE), &bound),
        InputTarget::Refused(unsupported),
        "no registry, no target"
    );
    assert!(rig.server.conns().is_empty(), "{:?}", rig.server.conns());
}

// A warm follow-up on a Herdr pane retires nothing: no kill, no host call.
#[test]
fn a_herdr_followup_retire_is_refused_and_kills_nothing() {
    let rig = rig();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let gate = herdr(&target);
    let spy = SpyGuard::install(SpyState::default());
    let retired = FollowupHost::herdr_for_test(gate)
        .retire_for_test("stranded_prompt_draft_recreate", "test");
    assert_eq!(
        retired,
        HostInputOutcome::Refused(InputRefusal::Unsupported(HostKind::Herdr))
    );
    HerdrInput::new_for_test(gate).retire(PANE, "stranded_prompt_draft_recreate", "test");
    assert!(spy.calls().is_empty(), "{:?}", spy.calls());
    assert!(rig.server.conns().is_empty(), "{:?}", rig.server.conns());
}

// `host_for(Herdr)` reads the one local endpoint but writes nothing: input has only the gate.
#[test]
fn host_for_herdr_reads_the_registry_endpoint_and_never_writes() {
    let rig = rig();
    let _registry = herdr_registry::force_for_test(registry(&rig, vec![SERVER]));
    let host = host_for(HostKind::Herdr);
    let pane = HostSessionRef::herdr_pane(PANE);
    assert_eq!(host.presence(pane), HostPresence::Present);
    let gated = Ok(HostMutation::Refused(HostRefusal::Precondition(
        "herdr_input_goes_through_its_mutation_gate".into(),
    )));
    assert_eq!(host.send_text(pane, "x"), gated);
    assert_eq!(host.send_keys(pane, &["Enter"]), gated);
    assert_eq!(host.interrupt(pane), gated);
    let methods: Vec<Value> = rig
        .server
        .conns()
        .into_iter()
        .map(|seen| seen.request.unwrap()["method"].clone())
        .collect();
    assert_eq!(methods, [json!("session.snapshot")], "no E7, no write");
}

// Only this node's endpoints register; no node id, no section or another node's registers none.
#[test]
fn the_boot_registry_holds_only_this_nodes_endpoints() {
    let built = |local: Option<&str>, channels: &[(u64, &str)]| {
        let _boot = crate::config::session_hosts::force_for_test(local, channels);
        crate::config::session_hosts::with_boot(|boot| HerdrRegistry::build(boot.unwrap()))
    };
    assert!(
        built(Some("mac-mini"), &[(1, "mac-mini")])
            .sole_host_for_test()
            .is_some()
    );
    assert!(built(Some("mac-mini"), &[(1, "mac-book")]).is_empty());
    assert!(built(None, &[(1, "mac-mini")]).is_empty());
    assert!(built(Some("mac-mini"), &[]).is_empty());
}

use crate::services::termination_audit::host_terminate::herdr_terminate::{
    HerdrTerminateResult, OperatorTerminateWarrant, TerminateRefusal, terminate_herdr_once,
};

// Isolate the live config snapshot from parallel tests that install their own config.
fn run_terminate_child(name: &str) -> bool {
    let name = format!("services::discord::krx_session_host_test_host::herdr_gate::{name}");
    if let Some(child) = std::env::var_os(TERMINATE_TEST_CHILD) {
        assert_eq!(child, name.as_str());
        return false;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env(TERMINATE_TEST_CHILD, &name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success()
            && stdout
                .lines()
                .filter(|line| line.starts_with("test result:"))
                .count()
                == 1
            && stdout.lines().any(|line| line
                .starts_with("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; ")),
        "{name}: {}\n{stdout}\n{stderr}",
        output.status
    );
    eprintln!("isolated child verified: {name}; selected=1");
    true
}

fn terminate(target: &InputTarget) -> HerdrTerminateResult {
    terminate_herdr_once(OperatorTerminateWarrant::issue(herdr(target).clone()))
}

#[test]
fn operator_warrant_cannot_cross_to_a_tmux_host() {
    use crate::services::session_host::{HostRefusal, TmuxHost};
    use crate::services::termination_audit::host_terminate::{
        HostTerminateEffect, HostTerminateWarrant, terminate_hosted_session,
    };

    if run_terminate_child("operator_warrant_cannot_cross_to_a_tmux_host") {
        return;
    }
    let rig = rig();
    let switch = LiveTerminateSwitch::new();
    switch.set(Some(true));
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let operator = OperatorTerminateWarrant::issue(herdr(&target).clone());
    let warrant = HostTerminateWarrant::from_operator_for_test(operator);
    let result = terminate_hosted_session(&TmuxHost, warrant);
    assert!(
        matches!(
            result,
            HostTerminateEffect::Refused(HostRefusal::Precondition(_))
        ),
        "{result:?}"
    );
    assert!(rig.server.mutations().is_empty());
}

#[test]
fn m0_terminate_off_has_zero_effect() {
    if run_terminate_child("m0_terminate_off_has_zero_effect") {
        return;
    }
    let rig = rig();
    let switch = LiveTerminateSwitch::new();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    for off in [None, Some(false)] {
        switch.set(off);
        let before = rig.server.conns().len();
        let result = terminate(&target);
        assert!(rig.server.mutations().is_empty());
        assert_eq!(
            result,
            HerdrTerminateResult::Refused(TerminateRefusal::Disabled)
        );
        assert_eq!(
            rig.server.conns().len(),
            before,
            "disabled owner performs no I/O"
        );
        herdr(&target).pin_terminate_for_test().unwrap();
        assert_eq!(
            herdr(&target).send_close_pinned_for_test(),
            CloseEffect::NotSent("herdr_terminate_disabled".into())
        );
        assert!(rig.server.mutations().is_empty());
    }
    switch.set(Some(true));
    herdr(&target).pin_terminate_for_test().unwrap();
    switch.set(Some(false));
    assert_eq!(
        herdr(&target).send_close_pinned_for_test(),
        CloseEffect::NotSent("herdr_terminate_disabled".into())
    );
    assert!(
        rig.server.mutations().is_empty(),
        "a pinned on snapshot cannot survive switch off"
    );
    switch.set(Some(true));
    assert_eq!(terminate(&target), HerdrTerminateResult::Acknowledged);
    switch.set(Some(false));
    assert_eq!(
        terminate(&target),
        HerdrTerminateResult::Refused(TerminateRefusal::Disabled)
    );
    assert_eq!(rig.server.mutations().len(), 1);
}

#[test]
fn m0_close_effect_positive() {
    if run_terminate_child("m0_close_effect_positive") {
        return;
    }
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let result = terminate(&target);
    let mutations = rig.server.mutations();
    assert_eq!(mutations.len(), 1);
    assert_eq!(result, HerdrTerminateResult::Acknowledged);
    assert_closed_method(&mutations[0]["method"]);
    assert_eq!(mutations[0]["params"], json!({"pane_id": PANE}));
    assert!(rig.server.conns().iter().all(|seen| seen.after_reply == 0));
    assert!(matches!(
        herdr(&target).send_close_pinned_for_test(),
        CloseEffect::NotSent(_)
    ));
    assert_eq!(rig.server.mutations().len(), 1, "one consumed judgment");
}

#[test]
fn m0_terminate_admission_off_still_judges() {
    if run_terminate_child("m0_terminate_admission_off_still_judges") {
        return;
    }
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    let _off = herdr_admission::force_for_test(Admission::new(false, None));
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let result = terminate(&target);
    assert_eq!(rig.server.mutations().len(), 1);
    assert_eq!(result, HerdrTerminateResult::Acknowledged);
    for (restore, os, why) in [
        (
            off_where_dialled as Restore,
            replaced_provider as Os,
            HerdrGateRefusal::ProviderReplaced,
        ),
        (
            not_canonical as Restore,
            launched_os as Os,
            HerdrGateRefusal::RestoreUnverified(RestoreUnverified::ConfigNotCanonical),
        ),
        (
            off_where_dialled as Restore,
            other_nonce as Os,
            HerdrGateRefusal::OtherNonce,
        ),
    ] {
        let refused = hosted_target(&rig, vec![SERVER], restore, os(&rig));
        assert_eq!(
            terminate(&refused),
            HerdrTerminateResult::Refused(TerminateRefusal::Gate(why))
        );
    }
    std::fs::write(marker_path(), "tmux").unwrap();
    assert_eq!(
        terminate(&target),
        HerdrTerminateResult::Refused(TerminateRefusal::Gate(HerdrGateRefusal::MarkerOtherHost))
    );
    assert_eq!(rig.server.mutations().len(), 1);
}

// The pane-verified override admits only an absent marker and only for a terminate: another
// host, an unreadable or unrecognized marker, and input or cancel keys stay refused unwritten.
#[test]
fn by_pane_override_admits_only_an_absent_marker_for_terminate() {
    if run_terminate_child("by_pane_override_admits_only_an_absent_marker_for_terminate") {
        return;
    }
    use HerdrGateRefusal as Why;
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let InputTarget::Herdr(target) = target else {
        panic!("not a Herdr target");
    };
    let target = target.verified_by_pane();
    let close = || terminate_herdr_once(OperatorTerminateWarrant::issue(target.clone()));
    let path = marker_path();
    for (marker, why) in [
        (Some("tmux"), Why::MarkerOtherHost),
        (Some("zellij"), Why::MarkerUnverified),
        (Some("<dir>"), Why::MarkerUnverified),
    ] {
        let _ = std::fs::remove_file(&path);
        match marker {
            Some("<dir>") => std::fs::create_dir(&path).unwrap(),
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => {}
        }
        let refused = HerdrTerminateResult::Refused(TerminateRefusal::Gate(why));
        assert_eq!(close(), refused, "{marker:?}");
    }
    std::fs::remove_dir(&path).unwrap();
    for plan in [
        &[TuiInputAction::Literal("x".into()), TuiInputAction::Enter][..],
        &[TuiInputAction::Escape][..],
    ] {
        let refused = InputRun::Refused(InputRefusal::Herdr(Why::MarkerUnverified));
        assert_eq!(host_input::run_herdr(&target, plan, None), refused);
    }
    assert!(rig.server.mutations().is_empty() && rig.server.sends().is_empty());
    assert_eq!(close(), HerdrTerminateResult::Acknowledged);
    assert_eq!(rig.server.mutations().len(), 1);
}

#[test]
fn m0_close_witness_mismatch_zero_bytes() {
    if run_terminate_child("m0_close_witness_mismatch_zero_bytes") {
        return;
    }
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    let target = hosted_target(
        &rig,
        vec![SERVER, SERVER, SERVER, SERVER, 8],
        off_where_dialled,
        launched_os(&rig),
    );
    assert!(
        matches!(terminate(&target), HerdrTerminateResult::NotSent(why) if why.contains("server changed"))
    );
    assert!(rig.server.mutations().is_empty());
    let write = rig.server.conns().last().cloned().unwrap();
    assert!(
        write.request.is_none() && write.after_reply == 0,
        "{write:?}"
    );
}

fn assert_closed_method(method: &Value) {
    assert_eq!(method.as_str(), Some("pane.close"));
}

#[test]
fn m0_close_requires_both_stamps() {
    if run_terminate_child("m0_close_requires_both_stamps") {
        return;
    }
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    for (os, why) in [
        (replaced_root as Os, HerdrGateRefusal::RootReplaced),
        (replaced_provider as Os, HerdrGateRefusal::ProviderReplaced),
        (
            missing_provider_stamp as Os,
            HerdrGateRefusal::PaneUnverified { transient: true },
        ),
    ] {
        let target = hosted_target(&rig, vec![SERVER], off_where_dialled, os(&rig));
        let result = terminate(&target);
        assert!(rig.server.mutations().is_empty());
        assert_eq!(
            result,
            HerdrTerminateResult::Refused(TerminateRefusal::Gate(why))
        );
    }
    let mut unproven = stored(&rig.server, HostedState::Bound);
    unproven.expected = None;
    assert!(
        HerdrTarget::new_for_test(
            endpoint(&rig.server),
            transport(&rig.server, vec![SERVER]),
            &unproven
        )
        .is_none()
    );
    assert!(rig.server.mutations().is_empty());
}

#[test]
fn m0_terminate_request_pair_is_exact() {
    if run_terminate_child("m0_terminate_request_pair_is_exact") {
        return;
    }
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let gate = herdr(&target);
    let mut close_results = Vec::new();
    let mut input_results = Vec::new();
    let close = HerdrRequest::PaneClose {
        pane_id: PANE.into(),
    };
    for input in [Mutation::Input, Mutation::Cancel] {
        gate.pin(input).unwrap();
        close_results.push(gate.send_close_pinned_for_test());
        gate.pin(input).unwrap();
        input_results.push(gate.send_pinned_for_test(close.clone()));
    }
    gate.pin_terminate_for_test().unwrap();
    input_results.push(gate.send_pinned_for_test(close));
    for request in [
        HerdrRequest::PaneSendText {
            pane_id: PANE.into(),
            text: "x".into(),
        },
        HerdrRequest::PaneSendKeys {
            pane_id: PANE.into(),
            keys: vec!["esc".into()],
        },
        HerdrRequest::PaneSendInput {
            pane_id: PANE.into(),
            text: "x".into(),
            keys: vec!["enter".into()],
        },
    ] {
        gate.pin_terminate_for_test().unwrap();
        input_results.push(gate.send_pinned_for_test(request));
    }
    assert!(rig.server.mutations().is_empty());
    assert!(
        close_results
            .iter()
            .all(|r| matches!(r, CloseEffect::NotSent(_)))
    );
    assert!(
        input_results
            .iter()
            .all(|r| matches!(r, Ok(HostMutation::Refused(_))))
    );
}

#[test]
fn m0_close_unknown_version_refused() {
    if run_terminate_child("m0_close_unknown_version_refused") {
        return;
    }
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    *rig.server.version.lock().unwrap() = "0.9.2".into();
    let target = hosted_target(&rig, vec![SERVER], audited_version, launched_os(&rig));
    let result = terminate(&target);
    assert!(rig.server.mutations().is_empty());
    assert_eq!(
        result,
        HerdrTerminateResult::Refused(TerminateRefusal::Gate(
            HerdrGateRefusal::TerminateUnsupportedServer
        ))
    );
}

#[test]
fn m0_confirmation_required_no_escalation() {
    if run_terminate_child("m0_confirmation_required_no_escalation") {
        return;
    }
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    *rig.server.close_reply.lock().unwrap() = Some(json!({"error": {
        "code": "confirmation_required", "message": "closing this pane would close a worktree group"
    }}));
    let result = terminate(&target);
    let mutations = rig.server.mutations();
    assert_eq!(mutations.len(), 1);
    assert_eq!(result, HerdrTerminateResult::ConfirmationRequired);
    assert_eq!(mutations[0]["method"], "pane.close");
}

#[test]
fn m0_close_uncertain_reply_never_retries() {
    if run_terminate_child("m0_close_uncertain_reply_never_retries") {
        return;
    }
    let rig = rig();
    let _switch = LiveTerminateSwitch::new();
    let target = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    for body in [
        json!({"result": {"type": "future_close"}}),
        json!({"error": {"code": "other", "message": "unknown"}}),
    ] {
        *rig.server.close_reply.lock().unwrap() = Some(body);
        assert!(matches!(
            terminate(&target),
            HerdrTerminateResult::Indeterminate(_)
        ));
    }
    assert_eq!(
        rig.server.mutations().len(),
        2,
        "one mutation per explicit request"
    );
    let call = HerdrCall {
        id: "closed".into(),
        request: HerdrRequest::PaneClose {
            pane_id: PANE.into(),
        },
    };
    assert!(matches!(
        contract::close_result(
            &call,
            Err(contract::HerdrTransportError::AfterWrite("lost ACK".into()))
        ),
        CloseEffect::Indeterminate(_)
    ));
}

#[test]
fn m1_production_e7_rejects_unaudited_version_before_provenance() {
    use crate::services::session_host::herdr_for_test::observe::{
        self, ConfigRead, ServerProvenance,
    };
    use std::path::Path;
    struct NoReads;
    impl ServerProvenance for NoReads {
        fn process_start(&self, _: u32) -> Result<ProcessStart, RestoreUnverified> {
            panic!("unknown version must not reach process provenance")
        }
        fn process_env(&self, _: u32, _: &str) -> Result<Vec<String>, RestoreUnverified> {
            panic!("unknown version must not reach environment provenance")
        }
        fn read_config(&self, _: &Path) -> Result<ConfigRead, RestoreUnverified> {
            panic!("unknown version must not reach config provenance")
        }
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let endpoint = endpoint(&rig.server);
    let transport = transport(&rig.server, vec![SERVER]);
    *rig.server.version.lock().unwrap() = "0.9.2".into();
    assert_eq!(
        observe::read_restore_resume_with(transport.as_ref(), &endpoint, &NoReads),
        RestoreResume::Unverified(RestoreUnverified::VersionNotVerified)
    );
}

#[test]
fn m1_production_e7_accepts_audited_version() {
    use crate::services::session_host::herdr_for_test::observe::{
        self, ConfigRead, ServerProvenance,
    };
    use std::path::Path;
    struct Proven;
    impl ServerProvenance for Proven {
        fn process_start(&self, _: u32) -> Result<ProcessStart, RestoreUnverified> {
            Ok(start(1_000))
        }
        fn process_env(&self, _: u32, key: &str) -> Result<Vec<String>, RestoreUnverified> {
            Ok(vec![
                match key {
                    "HERDR_CONFIG_PATH" => "/adk/herdr/config.toml",
                    "XDG_CONFIG_HOME" => "/adk/herdr/xdg",
                    _ => panic!("unexpected key"),
                }
                .into(),
            ])
        }
        fn read_config(&self, _: &Path) -> Result<ConfigRead, RestoreUnverified> {
            Ok(ConfigRead {
                bytes: observe::CANONICAL_CONFIG.to_vec(),
                modified: UNIX_EPOCH + Duration::from_secs(900),
            })
        }
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let transport = transport(&rig.server, vec![SERVER]);
    assert!(matches!(
        observe::read_restore_resume_with(transport.as_ref(), &endpoint(&rig.server), &Proven),
        RestoreResume::Off { .. }
    ));
}

#[test]
fn m1_input_pin_races_terminate_across_fresh_targets() {
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let a = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    let b = hosted_target(&rig, vec![SERVER], off_where_dialled, launched_os(&rig));
    herdr(&a).pin(Mutation::Input).unwrap();
    assert!(matches!(
        herdr(&b).termination_fence(),
        Err(HerdrGateRefusal::MutationBusy)
    ));
    herdr(&a).discard_pin();
    let fence = herdr(&b).termination_fence().unwrap();
    assert!(matches!(
        herdr(&a).pin(Mutation::Input),
        Err(HerdrGateRefusal::MutationBusy)
    ));
    assert_eq!(rig.server.mutations(), Vec::<Value>::new());
    fence.reopen();
    drop(fence);
    herdr(&a).pin(Mutation::Input).unwrap();
    herdr(&a).discard_pin();
}

/// The termination service driven end to end against the fake server, a throwaway PG row and a
/// scripted OS.
mod service {
    use super::*;
    use crate::db::auto_queue::test_support::TestPostgresDb;
    pub(super) use crate::services::discord::herdr_terminate::{
        OperatorTerminate, TerminationResult, probe_settlement_window,
        terminate_explicit_herdr_for_test, test_queue, test_turn,
    };

    pub(super) const KEY: &str = "claude/hash/mac-mini:AgentDesk-claude-service";
    pub(super) const SUCCESSOR: &str = "fedcba9876543210fedcba9876543210";

    type CloseHook = Box<dyn FnOnce() + Send>;

    /// The recorded pane as the server lists it: gone from the start, after a close, or never.
    pub(super) struct PaneLife {
        inner: Arc<dyn HerdrTransport>,
        gone: AtomicBool,
        vanish_on_close: bool,
        on_close: Mutex<Option<CloseHook>>,
    }

    impl PaneLife {
        pub(super) fn new(rig: &Rig, gone: bool, vanish_on_close: bool) -> Arc<Self> {
            Arc::new(Self {
                inner: transport(&rig.server, vec![SERVER]),
                gone: AtomicBool::new(gone),
                vanish_on_close,
                on_close: Mutex::new(None),
            })
        }

        /// Runs once, after the close reached the server and before the service reads the end.
        pub(super) fn on_close(&self, hook: CloseHook) {
            *self.on_close.lock().unwrap() = Some(hook);
        }
    }

    impl HerdrTransport for PaneLife {
        fn call(
            &self,
            call: &HerdrCall,
        ) -> (
            crate::services::session_host::herdr_for_test::contract::HerdrOutcome,
            crate::services::session_host::herdr_for_test::contract::Witnessed,
        ) {
            let (mut result, witness) = self.inner.call(call);
            if matches!(call.request, HerdrRequest::SessionSnapshot {})
                && self.gone.load(Ordering::SeqCst)
                && let Ok(snapshot_reply) = &mut result
                && let Ok(
                    crate::services::session_host::herdr_for_test::model::HerdrResult::SessionSnapshot {
                        snapshot,
                    },
                ) = &mut snapshot_reply.body
            {
                snapshot.panes.clear();
            }
            (result, witness)
        }
        fn call_with_witness(
            &self,
            call: &HerdrCall,
            witness: &ServerWitness,
        ) -> crate::services::session_host::herdr_for_test::contract::HerdrOutcome {
            let outcome = self.inner.call_with_witness(call, witness);
            // The service's only witnessed write is its close; `closes` asserts the shape.
            if !call.request.is_read_only_for_test() {
                if self.vanish_on_close {
                    self.gone.store(true, Ordering::SeqCst);
                }
                if let Some(hook) = self.on_close.lock().unwrap().take() {
                    hook();
                }
            }
            outcome
        }
        fn server_witness(
            &self,
        ) -> crate::services::session_host::herdr_for_test::contract::Witnessed {
            self.inner.server_witness()
        }
        fn hello(
            &self,
        ) -> Result<
            crate::services::session_host::herdr_for_test::contract::ServerHello,
            RestoreUnverified,
        > {
            self.inner.hello()
        }
    }

    /// This node's registry, live switch and one PG row holding `row`, with its hold taken.
    pub(super) struct Service {
        pub(super) pool: sqlx::PgPool,
        db: TestPostgresDb,
        pub(super) shared: Arc<crate::services::discord::SharedData>,
        _registry: herdr_registry::ForcedRegistry,
        _node: crate::config::session_hosts::ForcedSessionHosts,
        _switch: LiveTerminateSwitch,
    }

    impl Service {
        pub(super) async fn start(
            rig: &Rig,
            pane: Arc<PaneLife>,
            os: Arc<ScriptedOs>,
            nonce: &str,
        ) -> Self {
            let _switch = LiveTerminateSwitch::new();
            let _registry = herdr_registry::force_for_test(
                HerdrRegistry::with_transport(endpoint(&rig.server), pane)
                    .with_reads((off_where_dialled, os)),
            );
            let _node = crate::config::session_hosts::force_for_test(Some("mac-mini"), &[]);
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let shared = crate::services::discord::make_shared_data_for_tests();
            let mut record = stored(&rig.server, HostedState::Bound);
            record.owner.discord_token_hash = shared.token_hash.clone();
            record.execution_nonce = nonce.into();
            record.source_ref.execution_nonce = nonce.into();
            if let Some(expected) = record.expected.as_mut() {
                expected.binding_nonce = nonce.into();
            }
            sqlx::query("INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash, channel_id, hosted_execution) VALUES ($1, 'claude', 'idle', 'discord_channel', $2, '1', $3)")
                .bind(KEY).bind(&shared.token_hash).bind(serde_json::to_value(&record).unwrap())
                .execute(&pool).await.unwrap();
            crate::services::claude::herdr_turn::hold(nonce).unwrap();
            Self {
                pool,
                db,
                shared,
                _registry,
                _node,
                _switch,
            }
        }

        pub(super) async fn terminate(&self, nonce: &str) -> TerminationResult {
            let request = OperatorTerminate {
                session_key: KEY.into(),
                execution_nonce: nonce.into(),
            };
            terminate_explicit_herdr_for_test(request, self.shared.clone(), &self.pool).await
        }

        /// The row's state and nonce.
        pub(super) async fn row(&self) -> (String, String) {
            sqlx::query_as("SELECT hosted_execution->>'state', hosted_execution->>'execution_nonce' FROM sessions WHERE session_key = $1")
                .bind(KEY).fetch_one(&self.pool).await.unwrap()
        }

        pub(super) async fn finish(self) {
            self.pool.close().await;
            self.db.drop().await;
        }
    }

    pub(super) fn closes(rig: &Rig) -> Vec<Value> {
        let mutations = rig.server.mutations();
        assert!(
            mutations
                .iter()
                .all(|m| m["params"] == json!({"pane_id": PANE})
                    && m["method"].as_str().is_some_and(|m| m.ends_with(".close"))),
            "{mutations:?}"
        );
        mutations
    }

    pub(super) fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    /// A launch of `nonce` under the rig's runtime root, its provider alive.
    pub(super) fn launch_of(nonce: &str) -> Arc<dyn ProcessOs> {
        Arc::new(FakeOs::launched(env_naming(&context(nonce))))
    }
}

use service::{PaneLife, Service, TerminationResult, block_on, closes};

#[test]
fn m1_service_missing_pane_absent_provider_retires_pg() {
    if run_terminate_child("m1_service_missing_pane_absent_provider_retires_pg") {
        return;
    }
    use service::{probe_settlement_window, test_queue};
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, true, false);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        let channel = serenity::model::id::ChannelId::new(1);
        test_queue::queue_original(&service.shared, channel).await;
        let mut record = stored(&rig.server, HostedState::Bound);
        record.owner.discord_token_hash = service.shared.token_hash.clone();
        let window = Arc::new(Mutex::new(None));
        let (probe_shared, probe_window) = (service.shared.clone(), window.clone());
        probe_settlement_window(Box::new(move || {
            Box::pin(async move {
                // Input that arrives after the hold is gone: a fresh target of the execution and the queue.
                let pane = herdr_registry::registry().target(&record).unwrap();
                let pinned = pane.pin(Mutation::Input);
                pane.discard_pin();
                let taken = test_queue::take_queued(&probe_shared, channel).await;
                *probe_window.lock().unwrap() = Some((
                    pinned,
                    taken,
                    test_queue::queued_texts(&probe_shared, channel).await,
                ));
            })
        }));
        assert_eq!(service.terminate(NONCE).await, TerminationResult::Retired);
        let (pinned, taken, queued) = window
            .lock()
            .unwrap()
            .take()
            .expect("settlement window observed");
        assert!(
            matches!(pinned, Err(HerdrGateRefusal::MutationBusy)),
            "{pinned:?}"
        );
        assert_eq!(taken, None, "no queued start before settlement");
        assert_eq!(queued, vec![test_queue::ORIGINAL.to_string()]);
        assert_eq!(
            test_queue::take_queued(&service.shared, channel)
                .await
                .as_deref(),
            Some(test_queue::ORIGINAL)
        );
        assert_eq!(
            test_queue::take_queued(&service.shared, channel).await,
            None
        );
        assert_eq!(service.row().await.0, "retired");
        assert!(!held(NONCE));
        assert!(
            rig.server.mutations().is_empty(),
            "a missing pane must never be closed again"
        );
        service.finish().await;
    });
}

#[test]
fn m1_last_pane_is_allowed_pg() {
    if run_terminate_child("m1_last_pane_is_allowed_pg") {
        return;
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, true);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        assert_eq!(service.terminate(NONCE).await, TerminationResult::Retired);
        let closes = closes(&rig);
        assert_eq!(closes.len(), 1);
        assert_eq!(closes[0]["params"], json!({"pane_id": PANE}));
        assert_eq!(service.row().await, ("retired".into(), NONCE.into()));
        assert!(!held(NONCE));
        service.finish().await;
    });
}

#[test]
fn m1_provider_survived_close_keeps_bound_pg() {
    if run_terminate_child("m1_provider_survived_close_keeps_bound_pg") {
        return;
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, true);
    let os = ScriptedOs::new(launched_os(&rig), Ok(true));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        assert_eq!(
            service.terminate(NONCE).await,
            TerminationResult::ProviderSurvivedClose
        );
        assert_eq!(closes(&rig).len(), 1);
        assert_eq!(service.row().await, ("bound".into(), NONCE.into()));
        assert!(held(NONCE), "a live provider keeps its mailbox hold");
        service.finish().await;
    });
}

#[test]
fn m1_unreadable_process_never_means_absent_pg() {
    if run_terminate_child("m1_unreadable_process_never_means_absent_pg") {
        return;
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, true);
    let os = ScriptedOs::new(launched_os(&rig), Err(RestoreUnverified::ProcessUnreadable));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        assert!(matches!(
            service.terminate(NONCE).await,
            TerminationResult::Indeterminate(_)
        ));
        assert_eq!(closes(&rig).len(), 1);
        assert_eq!(service.row().await, ("bound".into(), NONCE.into()));
        assert!(held(NONCE));
        service.finish().await;
    });
}

#[test]
fn m1_replaced_root_refuses_before_send_pg() {
    if run_terminate_child("m1_replaced_root_refuses_before_send_pg") {
        return;
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, true);
    let os = ScriptedOs::new(replaced_root(&rig), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        assert_eq!(
            service.terminate(NONCE).await,
            TerminationResult::Close(HerdrTerminateResult::Refused(TerminateRefusal::Gate(
                HerdrGateRefusal::RootReplaced
            )))
        );
        assert!(rig.server.mutations().is_empty());
        assert_eq!(service.row().await, ("bound".into(), NONCE.into()));
        assert!(held(NONCE));
        service.finish().await;
    });
}

#[test]
fn m1_afterwrite_never_auto_retries_pg() {
    if run_terminate_child("m1_afterwrite_never_auto_retries_pg") {
        return;
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, false);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    *rig.server.close_reply.lock().unwrap() = Some(json!({"result": {"type": "future_close"}}));
    block_on(async {
        let service = Service::start(&rig, pane, os.clone(), NONCE).await;
        assert!(matches!(
            service.terminate(NONCE).await,
            TerminationResult::Indeterminate(_)
        ));
        assert_eq!(
            closes(&rig).len(),
            1,
            "an uncertain close is never sent again on its own"
        );
        assert_eq!(service.row().await, ("bound".into(), NONCE.into()));
        assert!(held(NONCE));
        // A repeated command judges afresh: a root replaced since then refuses before any write.
        os.swap(replaced_root(&rig));
        assert_eq!(
            service.terminate(NONCE).await,
            TerminationResult::Close(HerdrTerminateResult::Refused(TerminateRefusal::Gate(
                HerdrGateRefusal::RootReplaced
            )))
        );
        assert_eq!(closes(&rig).len(), 1);
        assert!(held(NONCE));
        service.finish().await;
    });
}

#[test]
fn m1_confirmation_required_stops_pg() {
    if run_terminate_child("m1_confirmation_required_stops_pg") {
        return;
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, false);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    *rig.server.close_reply.lock().unwrap() = Some(json!({"error": {
        "code": "confirmation_required", "message": "closing this pane would close a worktree group"
    }}));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        assert_eq!(
            service.terminate(NONCE).await,
            TerminationResult::Close(HerdrTerminateResult::ConfirmationRequired)
        );
        assert_eq!(closes(&rig).len(), 1, "no group, workspace or second close");
        assert_eq!(service.row().await, ("bound".into(), NONCE.into()));
        assert!(held(NONCE));
        service.finish().await;
    });
}

#[test]
fn m1_stale_a_never_releases_b_pg() {
    if run_terminate_child("m1_stale_a_never_releases_b_pg") {
        return;
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, true);
    let os = ScriptedOs::new(service::launch_of(service::SUCCESSOR), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane, os, service::SUCCESSOR).await;
        assert_eq!(
            service.terminate(NONCE).await,
            TerminationResult::Refused("execution identity differs".into())
        );
        assert!(
            rig.server.mutations().is_empty(),
            "B's pane is never closed for A"
        );
        assert_eq!(
            service.row().await,
            ("bound".into(), service::SUCCESSOR.into())
        );
        assert!(held(service::SUCCESSOR));
        service.finish().await;
    });
}

#[test]
fn m1_retire_cas_failure_keeps_hold_pg() {
    if run_terminate_child("m1_retire_cas_failure_keeps_hold_pg") {
        return;
    }
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, true);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane.clone(), os, NONCE).await;
        let (pool, runtime) = (service.pool.clone(), tokio::runtime::Handle::current());
        let mut successor = stored(&rig.server, HostedState::Bound);
        successor.owner.discord_token_hash = service.shared.token_hash.clone();
        successor.execution_nonce = service::SUCCESSOR.into();
        // A successor row lands between the close and the retire CAS.
        pane.on_close(Box::new(move || {
            runtime.block_on(async {
                sqlx::query("UPDATE sessions SET hosted_execution = $2 WHERE session_key = $1")
                    .bind(service::KEY)
                    .bind(serde_json::to_value(&successor).unwrap())
                    .execute(&pool)
                    .await
                    .unwrap();
            });
        }));
        assert!(
            matches!(service.terminate(NONCE).await, TerminationResult::Indeterminate(why) if why.contains("CAS"))
        );
        assert_eq!(closes(&rig).len(), 1);
        assert_eq!(
            service.row().await,
            ("bound".into(), service::SUCCESSOR.into())
        );
        assert!(held(NONCE), "a failed CAS never releases the hold");
        service.finish().await;
    });
}

// A finalizer failing before it releases A reports Indeterminate; the done retire and hold
// release are reported, and A's token, the queue and the counter stay as they were.
#[test]
fn m2_already_finalized_with_active_a_is_indeterminate_pg() {
    if run_terminate_child("m2_already_finalized_with_active_a_is_indeterminate_pg") {
        return;
    }
    use service::{test_queue, test_turn};
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, true, false);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        let channel = serenity::model::id::ChannelId::new(1);
        let token = test_turn::start(&service.shared, channel, 51, "turn-a").await;
        test_queue::queue_original(&service.shared, channel).await;
        test_turn::arm_settlement_panic();
        let result = service.terminate(NONCE).await;
        assert!(
            matches!(&result, TerminationResult::Indeterminate(why) if why.contains("captured turn still active")),
            "{result:?}"
        );
        assert_eq!(service.row().await.0, "retired");
        assert!(
            !held(NONCE),
            "the partial completion is reported, not undone"
        );
        let active = test_turn::active(&service.shared, channel).await;
        assert!(active.is_some_and(|active| Arc::ptr_eq(&active, &token)));
        assert!(!token.cancelled.load(Ordering::Relaxed));
        assert_eq!(
            test_queue::queued_texts(&service.shared, channel).await,
            vec![test_queue::ORIGINAL.to_string()],
            "nothing finishes the channel or starts its queue"
        );
        assert_eq!(
            service.shared.restart.global_active.load(Ordering::Relaxed),
            1
        );
        assert!(rig.server.mutations().is_empty());
        service.finish().await;
    });
}

// The captured actor stops answering between the hold release and the settlement check;
// an unanswered read is never an idle mailbox.
#[test]
fn m2_settlement_mailbox_unreadable_is_indeterminate_pg() {
    if run_terminate_child("m2_settlement_mailbox_unreadable_is_indeterminate_pg") {
        return;
    }
    use service::{probe_settlement_window, test_turn};
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, true, false);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        let channel = serenity::model::id::ChannelId::new(1);
        // The mailbox actor lives on a runtime of its own, so the test can end it mid-service.
        let (started, stop) = (
            std::sync::mpsc::channel(),
            tokio::sync::oneshot::channel::<()>(),
        );
        let (shared, started_tx, stop_rx) = (service.shared.clone(), started.0, stop.1);
        let actor = thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    let token = test_turn::start(&shared, channel, 51, "turn-a").await;
                    started_tx.send(token).unwrap();
                    let _ = stop_rx.await;
                });
        });
        let token = started.1.recv().unwrap();
        let stopper = Arc::new(Mutex::new(Some((stop.0, actor))));
        let ended = Arc::new(AtomicBool::new(false));
        let (probe_stopper, probe_ended) = (stopper.clone(), ended.clone());
        probe_settlement_window(Box::new(move || {
            Box::pin(async move {
                let (stop, thread) = probe_stopper.lock().unwrap().take().unwrap();
                stop.send(()).unwrap();
                thread.join().unwrap();
                probe_ended.store(true, Ordering::SeqCst);
            })
        }));
        test_turn::arm_settlement_panic();
        let result = service.terminate(NONCE).await;
        assert!(
            ended.load(Ordering::SeqCst),
            "the actor ended inside the window"
        );
        assert!(
            matches!(&result, TerminationResult::Indeterminate(why) if why.contains("unreadable")),
            "{result:?}"
        );
        assert!(
            !test_turn::answers(&service.shared, channel).await,
            "the captured actor is gone"
        );
        assert!(!token.cancelled.load(Ordering::Relaxed));
        assert_eq!(service.row().await.0, "retired");
        assert!(!held(NONCE));
        service.finish().await;
    });
}

// The turn captured before the transition is replaced by B at the capture barrier; the
// recheck refuses with no close, no settlement of B and the execution's hold kept.
#[test]
fn m2_turn_changed_before_close_has_zero_effect_pg() {
    if run_terminate_child("m2_turn_changed_before_close_has_zero_effect_pg") {
        return;
    }
    use crate::services::discord::herdr_terminate::{probe_after_capture, test_turn};
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, true);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane, os, NONCE).await;
        let channel = serenity::model::id::ChannelId::new(1);
        let token_a = test_turn::start(&service.shared, channel, 51, "turn-a").await;
        let token_b = Arc::new(Mutex::new(None));
        let (shared, probe_a, probe_b) = (service.shared.clone(), token_a.clone(), token_b.clone());
        probe_after_capture(Box::new(move || {
            Box::pin(async move {
                test_turn::finish_naturally(&shared, channel, 51, "turn-a", &probe_a).await;
                let b = test_turn::start(&shared, channel, 61, "turn-b").await;
                *probe_b.lock().unwrap() = Some(b);
            })
        }));
        let result = service.terminate(NONCE).await;
        let token_b = token_b
            .lock()
            .unwrap()
            .take()
            .expect("the capture barrier ran");
        assert_eq!(
            result,
            TerminationResult::Refused("turn changed under transition".into())
        );
        assert!(
            rig.server.mutations().is_empty(),
            "no close for a changed turn"
        );
        assert_eq!(service.row().await, ("bound".into(), NONCE.into()));
        assert!(held(NONCE), "the execution keeps its hold");
        let active = test_turn::active(&service.shared, channel).await;
        assert!(active.is_some_and(|active| Arc::ptr_eq(&active, &token_b)));
        assert!(!token_b.cancelled.load(Ordering::Relaxed));
        assert_eq!(
            test_turn::inflight(channel),
            Some((61, Some("turn-b".into())))
        );
        assert_eq!(
            service.shared.restart.global_active.load(Ordering::Relaxed),
            1
        );
        service.finish().await;
    });
}

// A stop between the close and the retire CAS leaves the row Bound with hold, turn and fence; a
// rerun retires without a second close (a real restart also drops the mailbox turn and fence).
#[test]
fn m2t_u8_stop_between_close_and_cas_then_rerun_pg() {
    if run_terminate_child("m2t_u8_stop_between_close_and_cas_then_rerun_pg") {
        return;
    }
    use service::test_turn;
    let _lock = crate::config::shared_test_env_lock();
    let rig = rig();
    let pane = PaneLife::new(&rig, false, true);
    let os = ScriptedOs::new(launched_os(&rig), Ok(false));
    block_on(async {
        let service = Service::start(&rig, pane.clone(), os, NONCE).await;
        let channel = serenity::model::id::ChannelId::new(1);
        let token = test_turn::start(&service.shared, channel, 51, "turn-a").await;
        let (stopped_tx, stopped_rx) = tokio::sync::oneshot::channel::<()>();
        pane.on_close(Box::new(move || {
            let _ = stopped_tx.send(());
        }));
        // The stop fires inside the close call, so the run is dropped before it sees the reply.
        let first = tokio::select! {
            biased;
            _ = stopped_rx => None,
            result = service.terminate(NONCE) => Some(result),
        };
        assert_eq!(first, None, "the run stopped after its close");
        assert_eq!(closes(&rig).len(), 1);
        // The rerun loads this row as the service does: still Bound under the same nonce.
        let pool: &sqlx::PgPool = &service.pool;
        let bound = Some((HostedState::Bound, NONCE.to_string()));
        assert_eq!(row(pool, service::KEY).await, bound);
        assert!(held(NONCE), "no CAS ran, so the hold stays");
        let active = test_turn::active(&service.shared, channel).await;
        assert!(active.is_some_and(|active| Arc::ptr_eq(&active, &token)));
        let mut record = stored(&rig.server, HostedState::Bound);
        record.owner.discord_token_hash = service.shared.token_hash.clone();
        let target = herdr_registry::registry().target(&record).unwrap();
        let pinned = target.pin(Mutation::Input);
        target.discard_pin();
        assert!(
            pinned.is_err(),
            "the closed execution refuses input: {pinned:?}"
        );

        let rerun = service.terminate(NONCE).await;
        assert_eq!(rerun, TerminationResult::Retired);
        assert_eq!(closes(&rig).len(), 1, "an ended pane is never closed again");
        assert_eq!(service.row().await.0, "retired");
        assert!(!held(NONCE));
        assert!(test_turn::active(&service.shared, channel).await.is_none());
        assert!(!token.cancelled.load(Ordering::Relaxed));
        assert_eq!(
            service.shared.restart.global_active.load(Ordering::Relaxed),
            0
        );
        service.finish().await;
    });
}

#[path = "herdr_gate/root_replaced_tests.rs"]
mod root_replaced_tests;

#[path = "herdr_gate/policy_tests.rs"]
mod policy;

/// Claude's stash reaches a Herdr pane under the gate's own `ctrl+s` key name.
#[test]
fn ctrl_s_is_the_herdr_stash_key() {
    assert_eq!(herdr_key_for_test(HostKey::CtrlS), "ctrl+s");
}

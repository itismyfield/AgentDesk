//! The Herdr input executor from its real entry points: a real socket transport against an
//! in-process server that, like Herdr, answers the one request a connection carries and closes.
#![cfg(unix)]

#[path = "herdr_gate/enter_readmit_tests.rs"]
mod enter_readmit_tests;
#[path = "herdr_gate/notice_fence_tests.rs"]
mod notice_fence_tests;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use super::herdr_termination_rig::{
    LOGICAL, LiveTerminateSwitch, ScriptedOs, TERMINATE_TEST_CHILD, input_hold_active as held,
    off_where_dialled, row, start, stored,
};
use super::herdr_termination_rig_socket::{PANE, PROVIDER, SHELL, Server, serve};
use crate::config::TestRuntimeRootGuard;
use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::services::claude_tui::input::TuiInputAction;
use crate::services::claude_tui::{
    host_input, host_input::HostCapture, host_input::InputRefusal, host_input::InputRun,
    host_input::InputTarget, host_input::LegacyTmuxGate, host_input::StopCause,
    host_input::classify, host_input::run_plan,
};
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

use crate::services::session_host::HostMutation;
use crate::services::session_host::herdr_for_test::contract::{
    CloseEffect, HerdrTransport, ServerWitness,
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
use crate::services::session_host::{
    HostKind, ResolvedSessionTarget, SessionTargetInput, TargetHost, TargetSource,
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
    crate::services::session_host::session_temp_path(LOGICAL, "host_kind")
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

#[test]
fn a_foreground_child_gone_since_its_listing_does_not_refuse_the_prompt() {
    const CHILD: u32 = 30;
    let rig = rig();
    let gone = IdleCleanupOs::new(&rig.context, SHELL, PROVIDER);
    let mut unreadable =
        IdleCleanupOs::new(&rig.context, SHELL, PROVIDER).child(CHILD, PROVIDER, "node", &[]);
    unreadable.tree.as_mut().unwrap().remove(&CHILD);
    for (os, applied) in [(unreadable, false), (gone, true)] {
        let target = hosted_target(&rig, vec![SERVER], off_where_dialled, Arc::new(os));
        let run = run(&target, &[TuiInputAction::PasteBuffer("다음 입력".into())]);
        assert_eq!(run == InputRun::Applied, applied, "{run:?}");
        assert_eq!(rig.server.sends().len(), usize::from(applied));
    }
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

#[test]
fn an_adopted_pane_takes_keys_only_while_its_row_is_bound_pg() {
    use crate::db::dispatched_sessions::hosted_execution::external::{
        AdoptRow, adopt_external_pg, load_external_by_thread_pg,
    };
    use crate::services::cluster::intake_router_hook::owner_record::plan::retire_external;
    use crate::services::session_host::adopted as registered;
    const SID: &str = "82650000-0000-4000-8000-000000000021";
    const NEXT: &str = "82650000-0000-4000-8000-000000000022";
    let rig = &rig();
    let home = crate::config::runtime_root().unwrap().join("claude-home");
    std::fs::create_dir_all(home.join("sessions")).unwrap();
    let talks_in = |sid: &str| {
        let row = json!({"pid": PROVIDER, "startedAt": 1_002_500, "sessionId": sid});
        let active = home.join("sessions").join(format!("{PROVIDER}.json"));
        std::fs::write(active, row.to_string()).unwrap();
    };
    talks_in(SID);
    let transcript = home.join(format!("projects/work/{SID}.jsonl"));
    let transcript = transcript.display().to_string();
    std::fs::remove_file(marker_path()).unwrap();
    use crate::db::dispatched_sessions::hosted_execution::HostedOwnership;
    use crate::db::dispatched_sessions::hosted_execution::{AdoptedSource, ExternalAdoption};
    let granted = ServerWitness {
        socket: rig.server.path.clone(),
        pid: SERVER,
        start: start(1_000).identity,
    };
    let mut adopted = stored(&rig.server, HostedState::Bound);
    adopted.expected.as_mut().unwrap().provenance = "external_adoption:ppid+env;exec=?".into();
    adopted.source_ref.initial_source = Some(transcript.clone());
    adopted.ownership = HostedOwnership::ExternalOwned(ExternalAdoption {
        provider_session_id: SID.into(),
        transcript_path: transcript.clone(),
        parent: AdoptedSource {
            session_id: SID.into(),
            path: transcript,
            file: (1, 1),
            delivery_start: 0,
            prefix_hash: "hash".into(),
        },
        children: Vec::new(),
        server_identity: granted.identity_text(),
        owner_generation: 1,
        parent_channel_id: "2".into(),
        channel_name: "ops-t1".into(),
        cwd: "/work".into(),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (db, pool, elsewhere) = runtime.block_on(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate_with_max_connections(4).await;
        let elsewhere = db.connect_and_migrate_with_max_connections(2).await;
        let row = AdoptRow {
            session_key: "claude/hash/mac-mini:adopted",
            agent_id: None,
            cwd: "/work",
            record: &adopted,
        };
        adopt_external_pg(&pool, row, async { Ok(()) })
            .await
            .unwrap()
            .unwrap();
        assert!(registered::register(adopted.clone(), |_| None, &pool));
        (db, pool, elsewhere)
    });
    let target = |pid, os: FakeOs| {
        let reads = (
            off_where_dialled as Restore,
            Arc::new(os) as Arc<dyn ProcessOs>,
        );
        let _registry = herdr_registry::force_for_test(registry(rig, vec![pid]).with_reads(reads));
        InputTarget::from_hosted_target_for_test(&resolved(PANE), &adopted)
    };
    let live = || {
        FakeOs::launched(vec![
            "HOME=/home/operator".into(),
            "HERDR_SESSION=main".into(),
        ])
    };
    let input = [TuiInputAction::Literal("x".into()), TuiInputAction::Enter];
    let sent = rig.server.sends().len();
    let external = target(SERVER, live());
    assert_eq!(run(&external, &input), InputRun::Applied);
    assert_eq!(run(&external, &[TuiInputAction::Escape]), InputRun::Applied);
    assert_eq!(rig.server.sends().len(), sent + 3);

    let connections = rig.server.conns().len();
    assert_eq!(
        herdr(&external).pin(Mutation::Terminate),
        Err(HerdrGateRefusal::ExternalOwned)
    );
    assert_eq!(
        herdr(&external).termination_fence().err(),
        Some(HerdrGateRefusal::ExternalOwned)
    );
    assert_eq!(
        rig.server.conns().len(),
        connections,
        "refused before any I/O"
    );

    assert_eq!(
        run(&target(8, live()), &input),
        InputRun::Refused(InputRefusal::Herdr(HerdrGateRefusal::ServerChanged)),
        "a valid server other than the one adopted on"
    );
    let mut unread = live();
    unread.environ = Err(RestoreUnverified::ProcessUnreadable);
    for (case, os) in [
        ("reused pid", live().starting(PROVIDER, &[start(1_005)])),
        ("managed pane", FakeOs::launched(env_naming(&rig.context))),
        ("unread environment", unread),
    ] {
        let refused = run(&target(SERVER, os), &input);
        assert!(
            matches!(refused, InputRun::Refused(_)),
            "{case}: {refused:?}"
        );
    }
    assert_eq!(rig.server.sends().len(), sent + 3);
    assert!(rig.server.conns().iter().all(|seen| {
        seen.request
            .as_ref()
            .is_none_or(|call| call["method"] != crate::services::discord::krx_session_host_test_host::herdr_termination_rig::SINGLE_PANE_TERMINATION)
    }));

    let closing = close_execution_fence(&adopted).unwrap();
    assert!(matches!(run(&external, &input), InputRun::Refused(_)));
    assert_eq!(rig.server.sends().len(), sent + 3, "no write after closing");
    closing.reopen();
    drop(closing);

    herdr(&external).pin(Mutation::Cancel).unwrap();
    talks_in(NEXT);
    let _ = herdr(&external).interrupt();
    assert_eq!(
        rig.server.sends().len(),
        sent + 3,
        "the pane moved to another conversation after the key was judged"
    );
    talks_in(SID);

    herdr(&external).pin(Mutation::Cancel).unwrap();
    runtime.block_on(async {
        let row = load_external_by_thread_pg(&elsewhere, "1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            retire_external(&elsewhere, &row, NONCE, "unbound").await,
            Ok(true)
        );
    });
    let _ = herdr(&external).interrupt();
    assert_eq!(
        rig.server.sends().len(),
        sent + 3,
        "another node unbound the pane after the key was judged"
    );
    registered::forget(NONCE);
    runtime.block_on(async {
        pool.close().await;
        elsewhere.close().await;
        db.drop().await;
    });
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
        let guard = host_input::SpyGuard::install(Default::default());
        let ran = run_plan(&target, &LegacyTmuxGate, &plan, None);
        assert!(guard.calls().is_empty());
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
    use crate::db::test_postgres_db::TestPostgresDb;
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

#[derive(Clone)]
struct IdleCleanupOs {
    env: Vec<String>,
    tree: Option<std::collections::BTreeMap<u32, u32>>,
    commands: std::collections::HashMap<u32, (String, Vec<String>)>,
    new_child: Option<u32>,
}

impl IdleCleanupOs {
    fn new(context: &std::path::Path, shell: u32, provider: u32) -> Self {
        Self {
            env: env_naming(context),
            tree: Some([(provider, shell)].into()),
            commands: std::collections::HashMap::new(),
            new_child: None,
        }
    }

    fn child(mut self, pid: u32, parent: u32, exec: impl Into<String>, args: &[&str]) -> Self {
        self.tree.as_mut().unwrap().insert(pid, parent);
        self.commands.insert(
            pid,
            (
                exec.into(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
            ),
        );
        self
    }
}

impl ProcessOs for IdleCleanupOs {
    fn descendants(
        &self,
        _: u32,
    ) -> Result<std::collections::BTreeMap<u32, u32>, RestoreUnverified> {
        self.tree
            .clone()
            .ok_or(RestoreUnverified::ProcessUnreadable)
    }

    fn argv(&self, pid: u32) -> Result<Vec<String>, RestoreUnverified> {
        self.commands
            .get(&pid)
            .map(|(_, args)| args.clone())
            .ok_or(RestoreUnverified::ProcessUnreadable)
    }

    fn exists(&self, pid: u32) -> Result<bool, RestoreUnverified> {
        Ok(self.start(pid).is_ok())
    }

    fn parent(&self, pid: u32) -> Result<u32, RestoreUnverified> {
        self.tree
            .as_ref()
            .and_then(|tree| tree.get(&pid).copied())
            .ok_or(RestoreUnverified::ProcessUnreadable)
    }

    fn start(&self, pid: u32) -> Result<ProcessStart, RestoreUnverified> {
        use crate::services::session_host::herdr_socket_rig_tests::{PROVIDER, SHELL};
        if pid != SHELL && pid != PROVIDER && !self.commands.contains_key(&pid) {
            return Err(RestoreUnverified::ProcessUnreadable);
        }
        let seconds = match pid {
            SHELL => 1_001,
            PROVIDER => 1_002,
            _ => 1_003 + u64::from(pid),
        };
        let mut started = start(seconds);
        if self.new_child == Some(pid) {
            started.wall_clock = std::time::SystemTime::now();
        }
        Ok(started)
    }

    fn environ(&self, _: u32) -> Result<Vec<String>, RestoreUnverified> {
        Ok(self.env.clone())
    }

    fn exec_path(&self, pid: u32) -> Option<String> {
        self.commands.get(&pid).map(|(exec, _)| exec.clone())
    }
}

fn resident_stdio_executable(home: &std::path::Path, name: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = home.join(name);
    std::fs::write(&path, "").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path.canonicalize().unwrap().display().to_string()
}

fn write_owner_only_profile(path: &std::path::Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    let home = path.parent().unwrap();
    std::fs::set_permissions(home, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

const IDLE_CLAUDE: &str = "AgentDesk-claude-idle8128";
const IDLE_CLAUDE_SID: &str = "81281100-0000-0000-0000-000000000001";

struct IdleClaude {
    row: crate::db::dispatched_sessions::hosted_execution::HostedExecution,
    path: std::path::PathBuf,
    context: std::path::PathBuf,
    at: chrono::DateTime<chrono::Utc>,
    _registry: herdr_registry::ForcedRegistry,
    rig: crate::services::session_host::herdr_socket_rig_tests::HerdrRig,
    root: TestRuntimeRootGuard,
}

impl Drop for IdleClaude {
    fn drop(&mut self) {
        crate::services::tui_prompt_dedupe::binding_events::set_test_root(None);
    }
}

fn idle_claude() -> IdleClaude {
    use std::os::unix::fs::MetadataExt;

    use crate::db::dispatched_sessions::hosted_execution::test_support::{location, owner, record};
    use crate::services::{
        agent_protocol::RuntimeHandoffKind,
        session_host::herdr_socket_rig_tests::{HerdrRig, KEY, NODE, PANE, SESSION},
        tui_prompt_dedupe::{
            TuiRuntimeBinding,
            binding_context::{BindingContext, PreparedIncarnation},
            binding_events::{self, BindingCause, CauseSource, HookSignal, Proposal, SourceId},
            register_tmux_runtime_binding,
        },
    };

    const CHANNEL: u64 = 812811;
    const LOGICAL: &str = IDLE_CLAUDE;
    const EXECUTION: &str = "81281100000000000000000000000001";
    const SID: &str = IDLE_CLAUDE_SID;
    let root = TestRuntimeRootGuard::new();
    let rig = HerdrRig::start();
    let registry = rig.registry_on_this_thread();
    let mut owner = owner(&CHANNEL.to_string());
    owner.provider = "claude".into();
    owner.logical_key = LOGICAL.into();
    owner.owner_node = NODE.into();
    owner.runtime_root = root.path().display().to_string();
    let mut row = record(&owner, EXECUTION, HostedState::Bound);
    let mut place = location(PANE);
    place.execution_node = NODE.into();
    place.endpoint_config_key = KEY.into();
    place.socket_addr = rig.socket().display().to_string();
    place.named_session = SESSION.into();
    row.location = Some(place);
    row.expected = Some(rig.expected(EXECUTION));

    let at = chrono::Utc::now() - chrono::Duration::hours(7);
    let projects = root.path().join("projects");
    let path = projects.join("fixture").join(format!("{SID}.jsonl"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let prepared = PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: owner.provider,
        created_at: at - chrono::Duration::hours(1),
        execution_nonce: EXECUTION.into(),
        tmux_session: LOGICAL.into(),
        channel_id: Some(CHANNEL),
        owner_runtime_root: owner.runtime_root,
        host: None,
        expected_native_session_id: Some(SID.into()),
        launch_mode: "fresh".into(),
        provider_root: Some(projects),
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    let user = json!({"type":"user","uuid":"turn","timestamp":at - chrono::Duration::seconds(1),
        "sessionId":SID,"message":{"content":"hello"}});
    let result = json!({"type":"result","timestamp":at,"sessionId":SID});
    std::fs::write(&path, format!("{user}\n{result}\n")).unwrap();

    let session_temp_path = crate::services::session_host::session_temp_path;
    std::fs::write(session_temp_path(LOGICAL, "host_kind"), "herdr").unwrap();
    std::fs::write(session_temp_path(LOGICAL, "spawn_nonce"), EXECUTION).unwrap();
    register_tmux_runtime_binding(
        LOGICAL,
        TuiRuntimeBinding {
            runtime_kind: RuntimeHandoffKind::ClaudeTui,
            output_path: path.display().to_string(),
            relay_output_path: None,
            input_fifo_path: None,
            session_id: Some(SID.into()),
            last_offset: 0,
            relay_last_offset: None,
        },
    );
    let published = at - chrono::Duration::minutes(1);
    let hook = HookSignal {
        event: "session_start".into(),
        source: Some("startup".into()),
        transcript_path: Some(path.display().to_string()),
        received_at: published,
        published_at: Some(published),
    };
    let metadata = std::fs::metadata(&path).unwrap();
    binding_events::set_test_root(Some(root.path()));
    binding_events::record_verified(
        &Proposal {
            channel_id: CHANNEL,
            provider: "claude",
            tmux_session: LOGICAL,
            session_id: Some(SID),
            path: path.to_str().unwrap(),
            replaced: None,
            cause: CauseSource::Hook(BindingCause::Startup),
            hook: Some(&hook),
        },
        &SourceId {
            session_id: SID.into(),
            path: path.clone(),
            dev: metadata.dev(),
            ino: metadata.ino(),
        },
    )
    .unwrap();

    rig.show_panes(&[PANE]);
    let rule = "─".repeat(44);
    let idle = format!("Claude Code\n\n{rule}\n❯ \n{rule}\n  MCP: 2");
    rig.answer(
        "pane.read",
        json!({"type":"pane_read","read":{
            "pane_id":PANE,"source":"visible","text":idle,"revision":7,"truncated":false
        }}),
    );
    IdleClaude {
        row,
        path,
        context: prepared.path,
        at,
        _registry: registry,
        rig,
        root,
    }
}

#[test]
fn ended_claude_turn_preserves_unknown_children_but_not_verified_resident_servers() {
    use std::io::Write;

    use crate::services::{
        claude_tui::activity,
        session_host::herdr_socket_rig_tests::{PROVIDER, SHELL},
    };

    const MCP: u32 = 30;
    const LSP: u32 = 31;
    const TOOL: u32 = 32;
    const CONFIGURED: u32 = 33;
    let claude = idle_claude();
    let (rig, row, context) = (&claude.rig, &claude.row, &claude.context);
    let configured = resident_stdio_executable(claude.root.path(), "claude-profile-stdio");
    let catalog =
        json!({"mcpServers":{"local":{"type":"stdio","command":configured, "args":["--stdio"]}}});
    write_owner_only_profile(
        &claude.root.path().join(".claude.json"),
        &catalog.to_string(),
    );
    rig.foreground(&[PROVIDER, MCP, LSP, CONFIGURED]);
    let os = IdleCleanupOs::new(context, SHELL, PROVIDER)
        .child(
            MCP,
            PROVIDER,
            "/opt/bin/python3.13",
            &["python3.13", "/opt/mcp/bin/mcp-server-memento"],
        )
        .child(
            LSP,
            PROVIDER,
            "/opt/bin/clangd",
            &["clangd", "--background-index"],
        )
        .child(
            CONFIGURED,
            PROVIDER,
            configured.clone(),
            &[&configured, "--stdio"],
        );
    rig.use_process_os_for_tests(Arc::new(os.clone()));
    let target = herdr_registry::registry().target(row).unwrap();
    target.idle_cleanup_proven(row, 360).unwrap();
    assert_eq!(target.hold_bound_foreground_idle(), Some(false));

    const TOOLS: [(&str, &[&str]); 6] = [
        ("/bin/bash", &["mcp-server-fetch"]),
        ("/bin/sleep", &["sleep", "90"]),
        ("/opt/claude", &["claude", "--agent"]),
        ("/usr/bin/rg", &["rg", "--files"]),
        ("/usr/bin/cargo", &["cargo", "test"]),
        ("/usr/bin/python3", &["python3", "/fixture/one-off.py"]),
    ];
    for (exec, args) in TOOLS {
        rig.use_process_os_for_tests(Arc::new(os.clone().child(TOOL, PROVIDER, exec, args)));
        assert!(target.idle_cleanup_proven(row, 360).is_err(), "{exec}");
    }
    rig.use_process_os_for_tests(Arc::new(os.clone().child(
        CONFIGURED,
        PROVIDER,
        configured.clone(),
        &[&configured, "--different"],
    )));
    assert!(target.idle_cleanup_proven(row, 360).is_err());
    rig.use_process_os_for_tests(Arc::new(os.clone().child(
        TOOL,
        MCP,
        "/bin/sleep",
        &["sleep"],
    )));
    assert!(target.idle_cleanup_proven(row, 360).is_err());
    let mut foreign = os.clone();
    foreign.env = vec!["AGENTDESK_BINDING_CONTEXT=/fixture/foreign.json".into()];
    rig.use_process_os_for_tests(Arc::new(foreign));
    assert!(target.idle_cleanup_proven(row, 360).is_err());
    let mut recent = os.clone();
    recent.new_child = Some(MCP);
    rig.use_process_os_for_tests(Arc::new(recent));
    assert!(target.idle_cleanup_proven(row, 360).is_err());
    let mut unreadable = os.clone();
    unreadable.tree = None;
    rig.use_process_os_for_tests(Arc::new(unreadable));
    assert!(target.idle_cleanup_proven(row, 360).is_err());

    rig.use_process_os_for_tests(Arc::new(os));
    let at = claude.at;
    let mut next = json!({"type":"user","uuid":"turn","timestamp":at - chrono::Duration::seconds(1),
        "sessionId":IDLE_CLAUDE_SID,"message":{"content":"hello"}});
    let result = json!({"type":"result","timestamp":at,"sessionId":IDLE_CLAUDE_SID});
    let background = json!({"type":"assistant","timestamp":at,"sessionId":IDLE_CLAUDE_SID,
        "message":{"content":[{"type":"tool_use","id":"task","name":"Bash","input":{"run_in_background":true}}]}});
    next["uuid"] = json!("next-turn");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&claude.path)
        .unwrap();
    writeln!(file, "{next}\n{background}\n{result}").unwrap();
    let snapshot = activity::observe(IDLE_CLAUDE);
    assert_eq!(snapshot.foreground, activity::Foreground::Idle);
    assert_eq!(snapshot.background, activity::Background::ChildPending);
    assert!(target.idle_cleanup_proven(row, 360).is_err());
}

#[test]
fn an_idle_claude_session_expires_on_the_records_claude_really_writes() {
    use crate::services::{
        agent_protocol::RuntimeHandoffKind,
        session_host::herdr_socket_rig_tests::{PROVIDER, SHELL},
        tui_prompt_dedupe::{TuiRuntimeBinding, register_tmux_runtime_binding},
    };

    let line = |mut record: serde_json::Value, at: chrono::DateTime<chrono::Utc>| {
        record["sessionId"] = json!(IDLE_CLAUDE_SID);
        record["timestamp"] = json!(at);
        format!("{record}\n")
    };
    let decide = |tail: &dyn Fn(chrono::DateTime<chrono::Utc>) -> String, stale: bool| {
        let claude = idle_claude();
        let before = std::fs::read_to_string(&claude.path).unwrap();
        std::fs::write(&claude.path, before + &tail(claude.at)).unwrap();
        if stale {
            register_tmux_runtime_binding(
                IDLE_CLAUDE,
                TuiRuntimeBinding {
                    runtime_kind: RuntimeHandoffKind::ClaudeTui,
                    output_path: claude
                        .root
                        .path()
                        .join("before-clear.jsonl")
                        .display()
                        .to_string(),
                    relay_output_path: None,
                    input_fifo_path: None,
                    session_id: Some("81281100-0000-0000-0000-000000000009".into()),
                    last_offset: 0,
                    relay_last_offset: None,
                },
            );
        }
        claude.rig.foreground(&[PROVIDER]);
        let os = IdleCleanupOs::new(&claude.context, SHELL, PROVIDER);
        claude.rig.use_process_os_for_tests(Arc::new(os));
        let target = herdr_registry::registry().target(&claude.row).unwrap();
        let proven = target.idle_cleanup_proven(&claude.row, 360);
        proven.err().map(|why| why.as_str())
    };
    let user = || json!({"type":"user","uuid":"next","message":{"content":"next"}});
    let result = || json!({"type":"result"});
    let stop = |prevented: bool| {
        json!({"type":"system","subtype":"stop_hook_summary","toolUseID":"stop",
            "preventedContinuation":prevented,"hookErrors":[],"hookAdditionalContext":[],"stopReason":""})
    };
    let launch = || {
        json!({"type":"assistant","message":{"stop_reason":"tool_use","content":[
            {"type":"tool_use","id":"bg","name":"Bash","input":{"run_in_background":true}}]}})
    };
    let launched = || {
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"bg","content":"running"}]},
            "toolUseResult":{"backgroundTaskId":"task-1"}})
    };
    let notice = "<task-notification>\n<task-id>task-1</task-id>\n<tool-use-id>bg</tool-use-id>\n<status>completed</status>\n</task-notification>";
    let after_launch = |at, end: serde_json::Value| {
        [user(), launch(), launched(), end, result()]
            .map(|record| line(record, at))
            .concat()
    };
    let origin = json!({"kind":"task-notification","producer":"session-task"});

    let large = |at| {
        let content = "x".repeat(224 * 1024);
        line(
            json!({"type":"attachment","attachment":{"type":"file","content":content}}),
            at,
        )
    };
    let short = |prevented| move |at| line(user(), at) + &line(stop(prevented), at);
    let local_command = |at| {
        let command = json!({"type":"user","uuid":"command","message":{"content":"/letter"}});
        let output = json!({"type":"system","subtype":"local_command","parentUuid":"command"});
        short(false)(at) + &line(command, at) + &line(output, at)
    };
    let earlier = |at: chrono::DateTime<chrono::Utc>| {
        let before = at - chrono::Duration::hours(2);
        after_launch(before, json!({"type":"mode"})) + &line(user(), at) + &line(result(), at)
    };
    let mut cases = vec![
        ("ended turn", None, decide(&|_| String::new(), false)),
        ("oversized trailing attachment", None, decide(&large, false)),
        (
            "runtime binding left on another file",
            None,
            decide(&|_| String::new(), true),
        ),
        (
            "short turn with only its Stop summary",
            None,
            decide(&short(false), false),
        ),
        (
            "local command after a short turn",
            None,
            decide(&local_command, false),
        ),
        (
            "Stop summary that prevented the end",
            Some("claude_foreground_unknown"),
            decide(&short(true), false),
        ),
        (
            "child of an execution that is gone",
            None,
            decide(&earlier, false),
        ),
    ];
    let stopped = |task: &str| {
        json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"kill","content":"stopped"}]},
            "toolUseResult":{"message":"stopped","task_id":task,"task_type":"local_bash"}})
    };
    let queued = json!({"type":"attachment","attachment":{"type":"queued_command","prompt":notice,
        "commandMode":"task-notification","origin":origin}});
    let delivered = json!({"type":"user","origin":origin,"message":{"content":notice}});
    let typed = json!({"type":"user","message":{"content":notice}});
    let pending = Some("claude_child_pending");
    for (name, expected, end) in [
        ("delivered completion", None, delivered),
        ("completion queued into a turn", None, queued),
        ("stopped task", None, stopped("task-1")),
        ("another task stopped", pending, stopped("task-2")),
        ("completion text typed by a person", pending, typed),
    ] {
        cases.push((
            name,
            expected,
            decide(&|at| after_launch(at, end.clone()), false),
        ));
    }
    cases.retain(|(_, expected, got)| expected != got);
    assert!(cases.is_empty(), "(case, expected, got): {cases:#?}");
}

#[test]
fn an_idle_claude_session_expires_with_a_project_scoped_mcp_server() {
    use crate::services::session_host::herdr_socket_rig_tests::{PROVIDER, SHELL};

    const SERVER: u32 = 34;
    let claude = idle_claude();
    let root = claude.root.path();
    let server = resident_stdio_executable(root, "claude-local-stdio");
    let catalog = json!({"mcpServers":{},"projects":{"/work":{"mcpServers":{
        "local":{"type":"stdio","command":server,"args":["--stdio"]}}}}});
    write_owner_only_profile(&root.join(".claude.json"), &catalog.to_string());
    claude.rig.foreground(&[PROVIDER, SERVER]);
    let target = herdr_registry::registry().target(&claude.row).unwrap();
    let proven = |args: &[&str]| {
        let os = IdleCleanupOs::new(&claude.context, SHELL, PROVIDER).child(
            SERVER,
            PROVIDER,
            server.clone(),
            args,
        );
        claude.rig.use_process_os_for_tests(Arc::new(os));
        let proven = target.idle_cleanup_proven(&claude.row, 360);
        proven.err().map(|why| why.as_str())
    };
    assert_eq!(proven(&[&server, "--stdio"]), None);
    assert_eq!(
        proven(&[&server, "--other"]),
        Some("foreground_extra_process")
    );
}

#[test]
fn an_idle_codex_session_is_dated_by_its_rollout_not_its_relay_spool() {
    use crate::services::{
        session_host::herdr_socket_rig_tests::{HerdrRig, IDLE_CODEX},
        tui_prompt_dedupe::{register_tmux_runtime_binding, runtime_binding_for_tmux_session},
    };

    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let idle = rig.idle_codex();
    let logical = &idle.row.owner.logical_key;
    let spool = crate::services::session_host::session_temp_path(logical, "jsonl");
    std::fs::write(&spool, "{\"type\":\"system\",\"subtype\":\"init\"}\n").unwrap();
    let mut binding = runtime_binding_for_tmux_session(logical).unwrap();
    binding.relay_output_path = Some(spool);
    register_tmux_runtime_binding(logical, binding);
    rig.show_text(IDLE_CODEX);
    let target = herdr_registry::registry().target(&idle.row).unwrap();
    let proven = target.idle_cleanup_proven(&idle.row, 360);
    assert_eq!(proven.err().map(|why| why.as_str()), None);
}

#[test]
fn ended_codex_rollout_requires_an_idle_pane_without_an_agent_indicator() {
    use crate::services::session_host::herdr_socket_rig_tests::{
        HerdrRig, IDLE_CODEX as IDLE, PROVIDER, SHELL,
    };

    const MCP: u32 = 31;
    const CONFIGURED: u32 = 32;
    let rig = HerdrRig::start();
    let _registry = rig.registry_on_this_thread();
    let idle = rig.idle_codex();
    let home = idle.root.path();
    let configured = resident_stdio_executable(home, "codex-profile-stdio");
    let config = "[mcp_servers.custom]\ncommand = \"codex-profile-stdio\"\nargs = [\"--stdio\"]\n";
    write_owner_only_profile(&home.join("config.toml"), config);
    let ended = std::fs::read_to_string(&idle.rollout).unwrap();
    let mut os = IdleCleanupOs::new(&idle.context, SHELL, PROVIDER)
        .child(
            MCP,
            PROVIDER,
            "/opt/bin/node",
            &[
                "node",
                "/opt/mcp/node_modules/@brave/brave-search-mcp-server/dist/index.js",
            ],
        )
        .child(
            CONFIGURED,
            PROVIDER,
            configured,
            &["codex-profile-stdio", "--stdio"],
        );
    os.env.push(format!("PATH={}", home.display()));
    rig.use_process_os_for_tests(Arc::new(os.clone()));
    rig.foreground(&[PROVIDER, MCP, CONFIGURED]);
    let target = herdr_registry::registry().target(&idle.row).unwrap();
    let admitted = |text: &str| {
        rig.show_text(text);
        target.idle_cleanup_proven(&idle.row, 360)
    };
    let proven = |text: &str| admitted(text).is_ok();
    let refused = |text: &str| admitted(text).is_err();
    let reason = |text: &str| admitted(text).unwrap_err().as_str();
    admitted(IDLE).unwrap();
    let mut recent = os.clone();
    recent.new_child = Some(MCP);
    rig.use_process_os_for_tests(Arc::new(recent));
    assert!(refused(IDLE));
    rig.use_process_os_for_tests(Arc::new(os.clone()));
    std::fs::write(
        home.join("config.toml"),
        format!("{config}enabled = false\n"),
    )
    .unwrap();
    assert!(refused(IDLE));
    write_owner_only_profile(&home.join("config.toml"), config);
    let working = format!("• Working (1s • esc to interrupt)\n{IDLE}");
    assert_eq!(reason(&working), "codex_active_turn");
    let shortcut = format!("{IDLE} · ← for agents");
    assert!(proven(&shortcut));
    assert!(proven(&format!("1. Previous answer\n{shortcut}")));
    assert!(proven(&format!("{IDLE}\n  ← for agents · ? for shortcuts")));
    assert!(proven(&shortcut.replace('›', "› unfinished draft")));
    assert!(proven(&format!("  [Image #1]\n{shortcut}")));
    assert!(refused(&format!("Approval required\n{shortcut}")));
    for suffix in [
        " · ← for agents",
        "\n  ← for agents · ? for shortcuts  ⚠ 2 warnings",
    ] {
        assert!(refused(&format!(
            "Select an option\n1. Continue\nenter to confirm\n{IDLE}{suffix}"
        )));
        assert!(refused(&format!(
            "Press enter to confirm or esc to cancel\n{IDLE}{suffix}"
        )));
        assert!(refused(&format!(
            "Select an option\n› 1. Continue\n  2. Cancel\nEnter to confirm · Esc to cancel\n{IDLE}{suffix}"
        )));
        assert!(refused(&format!(
            "Run command?\n› 1. Yes\n  2. No\n{IDLE}{suffix}"
        )));
    }
    assert!(refused(&format!("• Queued follow-up inputs\n{shortcut}")));
    assert_eq!(reason("unknown pane layout"), "codex_composer_unread");

    rig.use_process_os_for_tests(Arc::new(os.clone().child(
        30,
        PROVIDER,
        "/bin/sleep",
        &["sleep"],
    )));
    assert!(refused(&shortcut));
    rig.use_process_os_for_tests(Arc::new(os));
    let agent = json!({"type":"event_msg","timestamp":idle.ended,"payload":{
        "type":"sub_agent_activity","agent_thread_id":"a","kind":"started"
    }});
    std::fs::write(&idle.rollout, format!("{ended}{agent}\n")).unwrap();
    assert_eq!(reason(&shortcut), "codex_agent_indicator");
    let complete = json!({"type":"event_msg","timestamp":idle.ended,"payload":{
        "type":"item_completed","item":{"type":"SubAgentActivity","agent_thread_id":"a","kind":"completed"}
    }});
    std::fs::write(&idle.rollout, format!("{ended}{agent}\n{complete}\n")).unwrap();
    assert!(proven(&shortcut));
    assert!(proven(&format!(
        "Earlier discussion of ← for agents\n{IDLE}"
    )));
    let open = json!({"type":"event_msg","timestamp":idle.ended,"payload":{
        "type":"task_started","turn_id":"new","root_turn_id":"new"
    }});
    std::fs::write(&idle.rollout, format!("{ended}{open}\n")).unwrap();
    assert!(refused(&shortcut));
}

#[path = "herdr_gate/root_replaced_tests.rs"]
mod root_replaced_tests;

#[path = "herdr_gate/policy_tests.rs"]
mod policy;

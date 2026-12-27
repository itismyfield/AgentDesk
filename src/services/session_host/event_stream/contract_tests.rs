use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::super::herdr_core::HerdrCoreHost;
use super::super::model::{
    CreateError, CreateSpec, CreatedSession, HostError, HostKey, HostKind, HostLiveness,
    HostMutation, HostOscEvent, HostPresence, HostRefusal, HostResumeObservation, HostSessionRef,
    HostStatusObservation, InterruptOutcome, Osc7501State, TerminateOutcome,
};
use super::super::registry::session_core_rig_tests::FakeCore;
use super::super::rex::RexHost;
use super::super::traits::{HostOscEventStream, InteractiveSessionHost};
use super::{
    FIRST_STATUS_WAIT, FirstInput, FirstInputWaits, FirstSubmitOutcome, OscConnection,
    OscRawConnector, ReconnectingOscStream,
};
use crate::domain::provider::naming::build_hosted_session_name;
use crate::test_support::wait::{WAIT_CAP, join_within};

const CHANNEL: &str = "design";
const KOREAN: &str = "개발-방";
const SOON: Duration = Duration::from_secs(5);

fn each(contract: impl Fn(&FakeCore)) {
    for kind in [HostKind::HerdrCore, HostKind::Rex] {
        eprintln!("contract on {kind:?}");
        contract(&FakeCore::start(kind));
    }
}

fn argv() -> Vec<String> {
    ["/bin/sh", "-c", "exec claude --resume 한글"]
        .map(String::from)
        .into()
}

fn with_spec<R>(key: &str, run: impl FnOnce(&CreateSpec<'_>) -> R) -> R {
    let labels = [
        ("adk_provider", "claude".to_owned()),
        ("adk_logical", KOREAN.to_owned()),
    ];
    run(&CreateSpec {
        host_name: CHANNEL,
        cwd: Path::new("/work/개발-방"),
        argv: &argv(),
        env: &[("AGENTDESK_NOTE".into(), "값".into())],
        idempotency_key: key,
        labels: &labels,
    })
}

fn open(core: &FakeCore) -> (Arc<dyn InteractiveSessionHost>, CreatedSession) {
    let host = core.host();
    let created = with_spec("op-1", |spec| host.create(spec)).unwrap();
    (host, created)
}

fn at<'a>(host: &dyn InteractiveSessionHost, created: &'a CreatedSession) -> HostSessionRef<'a> {
    HostSessionRef {
        kind: host.kind(),
        name: &created.handle,
    }
}

fn next(stream: &mut Box<dyn HostOscEventStream>) -> Result<Option<HostOscEvent>, HostError> {
    stream.next_event(Instant::now() + SOON)
}

fn state(event: Result<Option<HostOscEvent>, HostError>) -> Osc7501State {
    match event {
        Ok(Some(HostOscEvent::Status7501(status))) => status.state,
        other => panic!("expected a status, got {other:?}"),
    }
}

#[test]
fn red_host_kind_osc_and_hosted_session_name() {
    for (host, stored, label) in [
        (HostKind::Retired, "herdr", "herdr"),
        (HostKind::HerdrCore, "herdr_core", "hc"),
        (HostKind::Rex, "rex", "rex"),
    ] {
        assert_eq!(HostKind::from_persisted(stored), Some(host));
        assert_eq!((host.as_str(), host.label()), (stored, label));
    }
    assert_eq!(HostKind::from_persisted("hc"), None);
    let names = [1, u64::MAX].map(build_hosted_session_name);
    assert_eq!(names, ["adk-1", "adk-18446744073709551615"]);
}

#[test]
fn contract_create_naming_and_korean_channel() {
    each(|core| {
        let (host, created) = open(core);
        assert!(host.capabilities().create);
        let pid = host.execution_pid(at(&*host, &created));
        assert_eq!(pid, Ok(Some(4_000)));
        let cwd = host.current_working_dir(at(&*host, &created)).unwrap();
        assert_eq!(cwd.as_deref(), Some(Path::new("/work/개발-방")));
        let world = core.world();
        let [session] = &world.sessions[..] else {
            panic!("one create opened {} sessions", world.sessions.len());
        };
        assert_eq!(
            (session.name.as_str(), session.key.as_str()),
            (CHANNEL, "op-1")
        );
        assert_eq!(session.argv, serde_json::json!(argv()));
        assert_eq!(session.env["AGENTDESK_NOTE"], "값");
        if core.kind() == HostKind::HerdrCore {
            assert_eq!(session.labels["adk_logical"], KOREAN);
        }
    });
}

#[test]
fn same_name_launches_recover_independently_after_a_rename_and_lost_reply() {
    each(|core| {
        let host = core.host();
        let start = |key| with_spec(key, |spec| host.create(spec));
        let recover = |key| host.find_by_idempotency_key(key);
        let first = start("first").unwrap();
        let second = start("second").unwrap();
        assert_ne!(first, second);
        assert_eq!(recover("first").unwrap(), Some(first.clone()));
        assert_eq!(recover("second").unwrap(), Some(second));
        core.world().sessions[0].name = "renamed".into();
        assert_eq!(recover("first").unwrap(), Some(first));
        core.world().lose_reply = true;
        assert!(matches!(start("third"), Err(CreateError::Indeterminate(_))));
        assert!(recover("third").unwrap().is_some());
        if core.kind() == HostKind::Rex {
            core.world().sessions[1].block_label = serde_json::json!("first");
            assert!(matches!(recover("first"), Err(HostError::Protocol(_))));
        }
    });
}

#[test]
fn korean_thread_and_agy_title_reach_the_host() {
    each(|core| {
        with_spec("thread", |spec| {
            core.host().create(&CreateSpec {
                host_name: KOREAN,
                labels: &[("adk_provider", "agy".into())],
                ..*spec
            })
        })
        .unwrap();
        let world = core.world();
        let session = &world.sessions[0];
        match core.kind() {
            HostKind::Rex => {
                assert_eq!(session.name, KOREAN);
                assert_eq!(session.labels, "Antigravity");
            }
            HostKind::HerdrCore => assert_eq!(session.labels["adk_name"], KOREAN),
            HostKind::Retired => unreachable!(),
        }
    });
}

#[test]
fn rex_idle_cleanup_closes_only_the_recorded_block() {
    use TerminateOutcome::{Closed, Refused};
    for (provider, expected) in [
        ("codex", Refused(HostRefusal::TargetMissing)),
        ("agy", Closed),
        ("claude", Closed),
    ] {
        let core = FakeCore::start(HostKind::Rex);
        let host = core.host();
        let created = with_spec("op", |spec| {
            host.create(&CreateSpec {
                argv: &[provider.into()],
                labels: &[("adk_provider", provider.into())],
                ..*spec
            })
        })
        .unwrap();
        let mut target = at(&*host, &created);
        match provider {
            "codex" => target.name = "session:0|block:missing",
            "agy" => core.world().beside = true,
            _ => core.world().sessions[0].block_label = serde_json::json!("shell"),
        }
        let result = host.terminate_idle(target, "op");
        assert_eq!(result, Ok(expected), "{provider}");
        let world = core.world();
        assert_eq!(world.sessions[0].live, provider == "codex");
        assert_eq!(world.sessions[0].destroyed, provider == "claude");
        assert_eq!(world.beside, provider == "agy");
    }
}

#[test]
fn contract_create_idempotent_recovery() {
    each(|core| {
        let host = core.host();
        let recover = |key| host.find_by_idempotency_key(key);
        core.world().lose_reply = true;
        let created = with_spec("op-1", |spec| host.create(spec));
        assert!(
            matches!(created, Err(CreateError::Indeterminate(_))),
            "{created:?}"
        );
        let found = recover("op-1").unwrap().expect("the opened session");
        assert_eq!(recover("op-1").unwrap(), Some(found.clone()));
        assert_eq!(core.world().sessions.len(), 1);

        host.terminate(at(&*host, &found)).unwrap();
        assert_eq!(recover("op-1"), Ok(None), "a dead session is not recovered");
        assert_eq!(core.world().sessions.len(), 1);
    });
}

#[test]
fn contract_event_stream_initial_snapshot_and_reconnect() {
    each(|core| {
        let (host, created) = open(core);
        core.world().sessions[0].report("blocked");
        let mut stream = host.subscribe_osc_events(at(&*host, &created)).unwrap();
        assert_eq!(state(next(&mut stream)), Osc7501State::Blocked);

        core.world().sessions[0].report("working");
        assert_eq!(state(next(&mut stream)), Osc7501State::Working);
        core.world().sessions[0].report("done");
        core.world().sessions[0].report_task("working");
        assert_eq!(state(next(&mut stream)), Osc7501State::Done);
        let quiet = stream.next_event(Instant::now() + Duration::from_millis(700));
        assert_eq!(quiet, Err(HostError::Timeout), "a turn ends once");

        {
            let mut world = core.world();
            world.down = true;
            world.restarts += 1;
        }
        let world = core.shared_world();
        let restarted = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(400));
            let mut world = world.lock().unwrap();
            world.sessions[0].status = Some("blocked");
            world.down = false;
        });
        assert_eq!(state(next(&mut stream)), Osc7501State::Blocked);
        join_within(restarted, WAIT_CAP);

        core.world().sessions[0].end(Some(7));
        let ended = next(&mut stream);
        let exit_code = Some(7);
        assert_eq!(ended, Ok(Some(HostOscEvent::Exited { exit_code })));
        assert_eq!(next(&mut stream), Ok(None));
    });
}

#[test]
fn a_status_rex_reported_before_its_event_stream_began_is_read_again() {
    let core = FakeCore::start(HostKind::Rex);
    let (host, created) = open(&core);
    core.world().missed_status = Some("idle");
    let mut stream = host.subscribe_osc_events(at(&*host, &created)).unwrap();
    let seen = stream.next_event(Instant::now() + Duration::from_millis(400));
    assert_eq!(state(seen), Osc7501State::Idle);
    let quiet = stream.next_event(Instant::now() + Duration::from_millis(400));
    assert_eq!(quiet, Err(HostError::Timeout));
}

#[test]
fn a_program_that_ended_before_its_first_rex_status_read_is_told_at_once() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let rex = dir.path().join("rex");
    let ended = serde_json::json!({"type": "session_event", "payload": {"event": {
        "type": "block_event", "payload": {"block_id": "block:0", "name": "child_exited",
            "payload": {"exit_code": 1}}}}});
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in\n*events*) echo '{ended}'; exec sleep 8;;\nesac\n\
         sleep 0.5\necho '{{\"records\": []}}'\n"
    );
    std::fs::write(&rex, script).unwrap();
    std::fs::set_permissions(&rex, PermissionsExt::from_mode(0o755)).unwrap();
    let host = RexHost::new(rex, dir.path().join("core.sock"));
    let session = HostSessionRef {
        kind: host.kind(),
        name: "session:0|block:0",
    };
    let mut stream = host.subscribe_osc_events(session).unwrap();
    let exit_code = Some(1);
    let told = next(&mut stream);
    assert_eq!(told, Ok(Some(HostOscEvent::Exited { exit_code })));
}

#[test]
fn the_event_stream_fails_only_after_its_last_retry() {
    struct Unreachable(u32);
    impl OscRawConnector for Unreachable {
        fn connect(&mut self, _: Instant) -> Result<OscConnection, HostError> {
            self.0 += 1;
            Err(HostError::Transport(format!("attempt {}", self.0)))
        }
    }
    let pauses = vec![Duration::from_millis(1); 3];
    let mut stream = ReconnectingOscStream::with_backoff(Unreachable(0), pauses);
    let lost = stream.next_event(Instant::now() + SOON);
    let Err(HostError::Transport(why)) = lost else {
        panic!("{lost:?}");
    };
    assert!(why.contains("attempt 4"), "{why}");
}

#[test]
fn a_core_that_answers_nothing_does_not_hold_its_reader_past_the_deadline() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let (socket, rex) = (dir.path().join("core.sock"), dir.path().join("rex"));
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    std::fs::write(&rex, "#!/bin/sh\nexec sleep 3\n").unwrap();
    std::fs::set_permissions(&rex, PermissionsExt::from_mode(0o755)).unwrap();
    let hosts: [Box<dyn InteractiveSessionHost>; 2] = [
        Box::new(HerdrCoreHost::new(socket.clone(), |_| None)),
        Box::new(RexHost::new(rex, socket)),
    ];
    for host in hosts {
        let session = HostSessionRef {
            kind: host.kind(),
            name: "session:0|block:0",
        };
        let mut stream = host.subscribe_osc_events(session).unwrap();
        let asked = Instant::now();
        let read = stream.next_event(asked + Duration::from_millis(200));
        assert_eq!(read, Err(HostError::Timeout), "{:?}", host.kind());
        assert!(asked.elapsed() < Duration::from_millis(1_500), "{read:?}");
    }
}

#[test]
fn a_core_that_answers_byte_by_byte_does_not_hold_its_caller_past_the_deadline() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("core.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let core = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let until = Instant::now() + Duration::from_secs(6);
        while Instant::now() < until && stream.write_all(b" ").is_ok() {
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    let host = HerdrCoreHost::new(socket, |_| None);
    let session = HostSessionRef {
        kind: host.kind(),
        name: "t0",
    };
    let asked = Instant::now();
    assert_eq!(host.liveness(session), HostLiveness::ProbeError);
    let held = asked.elapsed();
    assert!(held < Duration::from_secs(4), "held for {held:?}");
    join_within(core, WAIT_CAP);
}

#[test]
fn an_hc_core_that_is_not_running_is_woken_once_and_then_answers() {
    for leftover in [false, true] {
        let core = FakeCore::start(HostKind::HerdrCore);
        let wakes = core.woken_by_hc(leftover);
        assert_eq!(core.host().answers(), Ok(()), "leftover={leftover}");
        let woken = std::fs::read_to_string(wakes).unwrap();
        assert_eq!(woken, format!("{} ls\n", core.socket().display()));
        assert_eq!(core.world().calls, ["terminal.list"]);
    }
}

fn waits(ready: u64, start: u64) -> FirstInputWaits {
    FirstInputWaits {
        ready: Duration::from_millis(ready),
        start: Duration::from_millis(start),
    }
}

fn first_input(
    host: &dyn InteractiveSessionHost,
    created: &CreatedSession,
    text: &str,
    waits: FirstInputWaits,
) -> FirstSubmitOutcome {
    let session = at(host, created);
    let first = FirstInput {
        host,
        session,
        cancelled: &|| false,
        recorded: &|| Ok(false),
    };
    first.submit_within(waits, || host.submit_input(session, text))
}

#[test]
fn contract_first_input_wait_and_blocked_inject() {
    const INPUTS: [&str; 4] = ["- 첫째 항목\n--help", "--help", "-S x", "한 줄\n둘째 줄"];
    each(|core| {
        core.world()
            .program(|_| {}, |session| session.report("working"));
        let (host, created) = open(core);
        let world = core.shared_world();
        let ready = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let mut world = world.lock().unwrap();
            assert!(
                world.sessions[0].typed.is_empty(),
                "typed before the TUI was ready"
            );
            world.sessions[0].report("blocked");
        });
        let begun = Instant::now();
        let outcome = first_input(&*host, &created, INPUTS[0], waits(10_000, 5_000));
        assert_eq!(outcome, FirstSubmitOutcome::Started);
        assert!(
            begun.elapsed() < Duration::from_secs(8),
            "waited past the first status"
        );
        join_within(ready, WAIT_CAP);

        core.world().sessions[0].report("blocked");
        for text in &INPUTS[1..] {
            let ack = host.submit_input(at(&*host, &created), text).unwrap();
            assert_eq!(ack.mutation, HostMutation::Confirmed, "{text}");
        }
        assert_eq!(core.world().sessions[0].typed, INPUTS);
        assert!(
            core.world().sessions[0]
                .keys
                .iter()
                .all(|key| key == "enter")
        );
    });
}

#[test]
fn contract_first_input_15s_timeout_unstarted_not_delivered() {
    assert_eq!(FIRST_STATUS_WAIT, Duration::from_secs(15));
    each(|core| {
        let (host, created) = open(core);
        let outcome = first_input(&*host, &created, "잃은 입력", waits(200, 700));
        assert!(
            matches!(outcome, FirstSubmitOutcome::UnconfirmedNotDelivered(_)),
            "an input no turn followed is not delivered: {outcome:?}"
        );
        assert_eq!(core.world().sessions[0].typed, ["잃은 입력"]);

        core.world().sessions[0].report("idle");
        let outcome = first_input(&*host, &created, "또 잃은 입력", waits(5_000, 700));
        assert!(
            matches!(outcome, FirstSubmitOutcome::UnconfirmedNotDelivered(_)),
            "an idle report is not a turn: {outcome:?}"
        );
    });
}

#[test]
fn a_question_that_follows_the_first_input_is_not_its_turn() {
    each(|core| {
        core.world()
            .program(|_| {}, |session| session.report("blocked"));
        let (host, created) = open(core);
        core.world().sessions[0].report("idle");
        let outcome = first_input(&*host, &created, "막힌 입력", waits(5_000, 700));
        assert!(
            matches!(outcome, FirstSubmitOutcome::UnconfirmedNotDelivered(_)),
            "{:?}: {outcome:?}",
            core.kind()
        );
    });
}

#[test]
fn a_first_input_refused_while_the_program_starts_is_typed_once_in_the_same_session() {
    let core = FakeCore::start(HostKind::HerdrCore);
    core.world()
        .program(|_| {}, |session| session.report("working"));
    let (host, created) = open(&core);
    core.world().sessions[0].report("idle");
    core.world().starting = 2;
    let outcome = first_input(&*host, &created, "첫 입력", waits(5_000, 700));
    assert_eq!(outcome, FirstSubmitOutcome::Started);
    assert_eq!(core.world().sessions[0].typed, ["첫 입력"]);
}

#[test]
fn a_working_report_a_reconnect_repeats_is_not_a_started_turn() {
    each(|core| {
        let (host, created) = open(core);
        core.world().sessions[0].report("working");
        core.world().lose_reply = true;
        let world = core.shared_world();
        let lost = std::thread::spawn(move || {
            while world.lock().unwrap().sessions[0].typed.is_empty() {
                std::thread::sleep(Duration::from_millis(10));
            }
            world.lock().unwrap().restarts += 1;
        });
        let outcome = first_input(&*host, &created, "잃은 입력", waits(5_000, 1_500));
        assert_ne!(outcome, FirstSubmitOutcome::Started, "{:?}", core.kind());
        join_within(lost, WAIT_CAP);
    });
}

#[test]
fn a_cancel_after_the_first_input_is_not_a_started_turn() {
    each(|core| {
        let (host, created) = open(core);
        let session = at(&*host, &created);
        let cancelled = Cell::new(false);
        let first = FirstInput {
            host: &*host,
            session,
            cancelled: &|| cancelled.get(),
            recorded: &|| Ok(false),
        };
        let outcome = first.submit_within(waits(200, 700), || {
            let sent = host.submit_input(session, "x");
            cancelled.set(true);
            sent
        });
        assert_ne!(outcome, FirstSubmitOutcome::Started);
    });
}

#[test]
fn a_first_turn_that_ended_while_events_were_lost_counts_by_its_number() {
    let core = FakeCore::start(HostKind::HerdrCore);
    let (host, created) = open(&core);
    let world = core.shared_world();
    let lost = std::thread::spawn(move || {
        while world.lock().unwrap().sessions[0].typed.is_empty() {
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut world = world.lock().unwrap();
        (world.sessions[0].status, world.sessions[0].turn) = (Some("done"), 1);
        world.restarts += 1;
    });
    let outcome = first_input(&*host, &created, "짧은 질문", waits(200, 5_000));
    assert_eq!(outcome, FirstSubmitOutcome::Started);
    join_within(lost, WAIT_CAP);
}

#[test]
fn contract_interrupt_and_terminate_liveness() {
    each(|core| {
        let (host, created) = open(core);
        let session = at(&*host, &created);
        core.world().sessions[0].report("blocked");
        assert_eq!(
            host.interrupt(session, Duration::from_secs(1)),
            Ok(InterruptOutcome::SentUnverified),
            "a blocked program that ignored the key did not stop"
        );
        let keys = [HostKey::CtrlS, HostKey::Escape, HostKey::Enter];
        assert_eq!(host.send_keys(session, &keys), Ok(HostMutation::Confirmed));
        let escape = if host.kind() == HostKind::Rex {
            "escape"
        } else {
            "esc"
        };
        assert_eq!(
            core.world().sessions[0].keys,
            [escape, "ctrl+s", escape, "enter"]
        );
        assert!(matches!(
            host.observe_status(session),
            HostStatusObservation::Reported(status) if status.state == Osc7501State::Blocked
        ));

        core.world().down = true;
        assert_eq!(host.liveness(session), HostLiveness::ProbeError);
        assert_eq!(host.presence(session), HostPresence::ProbeFailed);
        core.world().down = false;
        assert_eq!(host.liveness(session), HostLiveness::Live);

        let mut stream = host.subscribe_osc_events(session).unwrap();
        assert_eq!(state(next(&mut stream)), Osc7501State::Blocked);
        assert_eq!(host.terminate(session), Ok(TerminateOutcome::Closed));
        let ended = next(&mut stream);
        assert!(
            matches!(ended, Ok(Some(HostOscEvent::Exited { .. }))),
            "a closed session never says so: {ended:?}"
        );
        assert_eq!(host.liveness(session), HostLiveness::DeadOrAbsent);
        assert_eq!(host.observe_status(session), HostStatusObservation::Exited);
        let again = host.terminate(session);
        assert_eq!(again, Ok(TerminateOutcome::AlreadyGone));
    });
}

#[test]
fn contract_post_sigkill_no_shell_fallback() {
    each(|core| {
        let (host, created) = open(core);
        let session = at(&*host, &created);
        let mut stream = host.subscribe_osc_events(session).unwrap();
        let silent = stream.next_event(Instant::now() + Duration::from_millis(400));
        assert_eq!(silent, Err(HostError::Timeout));
        core.world().sessions[0].end(None);
        assert!(matches!(
            next(&mut stream),
            Ok(Some(HostOscEvent::Exited { .. }))
        ));
        assert_eq!(host.liveness(session), HostLiveness::DeadOrAbsent);
        let ack = host.submit_input(session, "rm -rf /").unwrap();
        assert_eq!(
            ack.mutation,
            HostMutation::Refused(HostRefusal::TargetMissing)
        );
        let world = core.world();
        assert_eq!(
            world.sessions.len(),
            1,
            "no shell takes the dead session's place"
        );
        assert!(world.sessions[0].typed.is_empty());
    });
}

#[test]
fn only_a_trusted_chosen_resume_command_is_offered() {
    let core = FakeCore::start(HostKind::Rex);
    let (host, created) = open(&core);
    let offered = host.observe_resume_command(at(&*host, &created));
    let HostResumeObservation::Available(record) = offered else {
        panic!("{offered:?}");
    };
    assert_eq!(record.argv, ["codex", "resume", "native"]);

    let core = FakeCore::start(HostKind::HerdrCore);
    let (host, created) = open(&core);
    let offered = host.observe_resume_command(at(&*host, &created));
    assert_eq!(offered, HostResumeObservation::Unsupported);
}

#[test]
fn a_program_that_fails_at_once_leaves_no_rex_session() {
    let core = FakeCore::start(HostKind::Rex);
    core.world().program(|session| session.end(Some(1)), |_| {});
    let created = with_spec("op-1", |spec| core.host().create(spec));
    assert!(
        matches!(created, Err(CreateError::NotSent(_))),
        "{created:?}"
    );
    assert!(!core.world().sessions[0].live);
}

#[test]
fn osc7501_blocked_windows_survive_root_stream_deduplication() {
    use serde_json::json;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("hc.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let host = HerdrCoreHost::new(socket, |_| None);
    let session = HostSessionRef {
        kind: host.kind(),
        name: "t1",
    };
    let mut stream = host.subscribe_osc_events(session).unwrap();
    let server = std::thread::spawn(move || {
        let (mut peer, _) = listener.accept().unwrap();
        BufReader::new(&peer).read_line(&mut String::new()).unwrap();
        let blocked = |kind, msg| json!({"state":"blocked","kind":kind,"msg":msg});
        let first = blocked("permission", "private text");
        let root = json!({"state":"live","turn":4,"status":first});
        writeln!(peer, "{}", json!({"id":1,"result":{"terminals":[root]}})).unwrap();
        for status in [
            first,
            json!({"id":"task-1","state":"done"}),
            blocked("question", "private text"),
            blocked("question", "second prompt"),
            blocked("auth", "second prompt"),
            json!({"state":"working"}),
        ] {
            let data = json!({"status":status,"turn":4});
            let event = json!({"method":"event","params":{"type":"status","data":data}});
            writeln!(peer, "{event}").unwrap();
        }
    });
    let mut read = || {
        let Ok(Some(HostOscEvent::Status7501(record))) = next(&mut stream) else {
            panic!("missing root report")
        };
        assert_eq!(record.state, Osc7501State::Blocked);
        assert!(!format!("{record:?}").contains("private text"));
        record
    };
    let permission = read();
    let question = read();
    assert_ne!(permission, question);
    let replacement = read();
    assert_ne!(question, replacement);
    use super::super::model::BlockedKind;
    assert_eq!(permission.kind, Some(BlockedKind::Permission));
    assert_eq!(question.kind, Some(BlockedKind::Question));
    assert_eq!(replacement.kind, Some(BlockedKind::Question));
    assert_eq!(read().kind, Some(BlockedKind::Auth));
    assert_eq!(state(next(&mut stream)), Osc7501State::Working);
    join_within(server, WAIT_CAP);
}

#[test]
fn rex_root_status_preserves_the_prompt_across_repeated_reports() {
    use super::super::model::BlockedKind;
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let rex = dir.path().join("rex");
    let reply = dir.path().join("reply");
    std::fs::write(
        &rex,
        format!("#!/bin/sh\ncat >/dev/null\ncat '{}'\n", reply.display()),
    )
    .unwrap();
    std::fs::set_permissions(&rex, PermissionsExt::from_mode(0o755)).unwrap();
    let host = RexHost::new(rex, dir.path().join("rex.sock"));
    let session = HostSessionRef {
        kind: host.kind(),
        name: "session:0|block:0",
    };
    let read = |kind: Option<&str>, title: &str, time: u64| {
        let result = serde_json::json!({"records":[
            {"id":"child", "record":{"state":"done"}},
            {"id":"", "record":{"state":"blocked", "kind":kind, "title":title, "msg":"approve Bash: make", "updated_at":time}}
        ]});
        std::fs::write(&reply, result.to_string()).unwrap();
        let HostStatusObservation::Reported(status) = host.observe_status(session) else {
            panic!("no status")
        };
        assert_eq!(status.state, Osc7501State::Blocked);
        status
    };
    let first = read(Some("permission"), "one", 1);
    assert_eq!(first.kind, Some(BlockedKind::Permission));
    assert!(first.says("approve Bash: make"));
    assert_eq!(first, read(Some("permission"), "one", 2));
    assert_ne!(first, read(Some("permission"), "two", 2));
    assert_eq!(
        read(Some("question"), "one", 3).kind,
        Some(BlockedKind::Question)
    );
    assert_eq!(read(Some("auth"), "one", 4).kind, Some(BlockedKind::Auth));
    assert_eq!(read(None, "one", 5).kind, None);
}

#[test]
fn a_core_names_the_window_it_shows_and_takes_one_choice_key_at_a_time() {
    use super::super::model::BlockedKind;
    each(|core| {
        let (host, created) = open(core);
        let shown = "approve Bash: rm -rf build";
        core.world().sessions[0].ask("permission", shown);
        let HostStatusObservation::Reported(status) = host.observe_status(at(&*host, &created))
        else {
            panic!("no window")
        };
        assert_eq!(status.kind, Some(BlockedKind::Permission));
        assert!(status.says(shown) && !status.says("approve Bash: rm -rf /"));
        for key in [HostKey::digit(1), HostKey::digit(9), Some(HostKey::Escape)] {
            let sent = host.send_keys(at(&*host, &created), &[key.unwrap()]);
            assert_eq!(sent.unwrap(), HostMutation::Confirmed);
        }
        let escape = match host.kind() {
            HostKind::Rex => "escape",
            _ => "esc",
        };
        assert_eq!(core.world().sessions[0].keys, ["1", "9", escape]);
    });
    assert_eq!((HostKey::digit(0), HostKey::digit(10)), (None, None));
}

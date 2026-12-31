use super::session_core_rig_tests::FakeCore;
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
use crate::services::session_host::hosted_run::HostedRun;

fn each(check: impl Fn(&FakeCore, &CoreExecution)) {
    each_record(|core, record| check(core, &CoreExecution::of(record).unwrap()));
}

fn each_record(check: impl Fn(&FakeCore, &HostedExecution)) {
    for (kind, channel) in [(HostKind::HerdrCore, "7583401"), (HostKind::Rex, "7583402")] {
        let core = FakeCore::start(kind);
        let owner = test_support::owner(channel);
        let mut record = test_support::record(&owner, "registry-test", HostedState::Bound);
        let _hosts = core.take_over(&mut record, &[]);
        check(&core, &record);
    }
}

#[test]
fn retired_direct_launch_checks_the_process_even_without_a_spec() {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    let root = tempfile::tempdir().unwrap();
    let mut owner = test_support::owner("7583403");
    owner.runtime_root = root.path().to_str().unwrap().into();
    let nonce = "0198f3c27b1c7a10b5e2d4c6a8f01235";
    let mut record = test_support::pending(&owner, nonce);
    record.launch = None;
    record.direct = true;
    record.source_ref.initial_source = Some("test-relay".into());
    assert!(record.is_consistent());
    let node = Some(owner.owner_node.as_str());
    assert_eq!(recorded_on(&record, node).0, HostLiveness::ProbeError);
    record.state = HostedState::Retired;
    assert_eq!(recorded_on(&record, node).0, HostLiveness::DeadOrAbsent);

    let base = root.path().join("ar").join(nonce);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&base)
        .unwrap();
    let path = base.join("process.json");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    serde_json::to_writer(file, &process_stamp(std::process::id()).unwrap()).unwrap();
    assert_eq!(recorded_on(&record, node).0, HostLiveness::Live);
    std::fs::write(path, b"{").unwrap();
    assert_eq!(recorded_on(&record, node).0, HostLiveness::ProbeError);
}

#[test]
fn retired_execution_with_a_process_still_checks_the_core() {
    each_record(|core, record| {
        let mut record = record.clone();
        record.state = HostedState::Retired;
        assert_eq!(recorded_liveness(&record), HostLiveness::Live);
        core.world().sessions[0].end(Some(0));
        assert_eq!(recorded_liveness(&record), HostLiveness::DeadOrAbsent);
    });
}

#[test]
fn a_session_whose_program_reports_work_or_a_question_does_not_rest() {
    each(|core, running| {
        for (status, rests) in [
            (None, true),
            (Some("working"), false),
            (Some("blocked"), false),
            (Some("idle"), true),
            (Some("done"), true),
        ] {
            core.world().sessions[0].status = status;
            assert_eq!(running.rests(), rests, "{:?} {status:?}", core.kind());
        }
        core.world().sessions[0].live = false;
        assert!(!running.rests(), "{:?}", core.kind());
    });
}

#[test]
fn only_a_claude_followup_can_pass_an_unlabelled_permission_status() {
    use crate::domain::provider::ProviderKind;
    use crate::services::claude_tui::{
        host_input::{HostedPane, InputRefusal, InputRun},
        readiness::WaitCause,
    };
    each(|core, running| {
        for msg in [
            "trust this folder",
            "approve Bash: make",
            "multiple prompts",
        ] {
            core.world().sessions[0].ask("permission", msg);
            let sent = running.submit_checked("followup", true).unwrap();
            assert!(matches!(sent.mutation, HostMutation::Refused(_)), "{msg}");
        }
        core.world().sessions[0].ask("permission", "");
        let first = running.submit("first").unwrap();
        assert!(matches!(first.mutation, HostMutation::Refused(_)));
        assert_eq!(
            running.paste(&ProviderKind::Claude, "first"),
            InputRun::Refused(InputRefusal::Waits(WaitCause::Dialog))
        );
        let next = running.submit_checked("followup", true).unwrap();
        assert_eq!(next.mutation, HostMutation::Confirmed);
        assert_eq!(core.world().sessions[0].typed, ["followup"]);
    });
}

#[test]
fn codex_compact_never_types_into_an_approval_that_opens_before_submit() {
    use crate::services::claude_tui::input::compact::Outcome;

    each(|core, running| {
        core.world().sessions[0].report("idle");
        let states = std::cell::RefCell::new([false, true].into_iter());
        let current = || {
            if states.borrow_mut().next()? {
                core.world().sessions[0].ask("permission", "Approve?");
            }
            Some(true)
        };
        let result = running.compact(false, "codex-compact-approval", &current);
        assert!(matches!(result, Outcome::Refused(_)));
        let session = &core.world().sessions[0];
        assert!(session.typed.is_empty() && session.keys.is_empty());
    });
}

#[test]
fn a_close_ends_nothing_but_the_recorded_process() {
    each(|core, running| {
        let live = || core.world().sessions[0].live;
        core.reachable(false);
        assert_eq!(running.liveness(), HostLiveness::ProbeError);
        assert!(matches!(running.close(), Err(NotEnded::Refused(_))));
        core.reachable(true);
        let pressed = running.press(&[HostKey::Escape]);
        assert_eq!(pressed, Ok(HostMutation::Confirmed), "{:?}", core.kind());

        core.world().pid = Some(std::os::unix::process::parent_id());
        assert!(
            running.gone() && running.close().is_ok(),
            "{:?}",
            core.kind()
        );
        assert!(live(), "{:?} ended another program", core.kind());
        core.world().pid = Some(std::process::id());
        let pressed = running.press(&[HostKey::Escape]);
        assert!(
            matches!(pressed, Ok(HostMutation::Refused(_))),
            "{pressed:?}"
        );
        assert!(running.close().is_ok() && !live(), "{:?}", core.kind());
    });
}

#[test]
fn a_program_that_exited_before_its_host_noticed_is_gone() {
    each_record(|core, record| {
        let mut program = Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        core.world().pid = Some(program.id());
        let mut record = record.clone();
        record.expected.as_mut().unwrap().root = process_stamp(program.id()).unwrap();
        let running = CoreExecution::of(&record).unwrap();
        assert_eq!(running.liveness(), HostLiveness::Live);
        drop(program.stdin.take());
        program.wait().unwrap();
        assert!(core.world().sessions[0].live);
        assert!(running.gone(), "{:?}", core.kind());
        if core.kind() == HostKind::HerdrCore {
            assert!(running.close().is_ok());
        }
    });
}

#[test]
fn a_program_that_took_the_place_of_the_recorded_one_gets_no_input() {
    each(|core, running| {
        core.world().pid = Some(std::os::unix::process::parent_id());
        let sent = running.submit("남의 화면").map(|ack| ack.mutation);
        let pressed = running.press(&[HostKey::Enter]);
        let mut stopped_commands = 0;
        let stopped = HostedRun::interrupt(running, None, &|| None, &mut stopped_commands);
        assert_eq!(stopped_commands, 0);
        for taken in [sent, pressed, stopped] {
            let refused = matches!(taken, Ok(HostMutation::Refused(_)));
            assert!(refused, "{:?}: {taken:?}", core.kind());
        }
        let world = core.world();
        let session = &world.sessions[0];
        assert!(session.typed.is_empty() && session.keys.is_empty());
    });
}

#[test]
fn interrupt_waits_for_the_active_input_but_input_stays_nonblocking() {
    use crate::test_support::wait::{WAIT_CAP, recv_within};
    use std::sync::mpsc;
    each(|core, running| {
        let (entered, active) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        core.world().on_input = Some(Box::new(move |_| {
            entered.send(()).unwrap();
            resume.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        std::thread::scope(|threads| {
            let (wrote, writer) = mpsc::channel();
            threads.spawn(move || wrote.send(running.submit("붙여 넣는 글")).unwrap());
            active.recv_timeout(Duration::from_secs(2)).unwrap();
            let busy = running.press(&[HostKey::CtrlU]);
            let (starting, started) = mpsc::channel();
            let (finished, done) = mpsc::channel();
            threads.spawn(move || {
                starting.send(()).unwrap();
                finished.send(running.interrupt()).unwrap();
            });
            started.recv_timeout(Duration::from_secs(2)).unwrap();
            let early = done.recv_timeout(Duration::from_millis(250));
            release.send(()).unwrap();
            let written = recv_within(&writer, WAIT_CAP).unwrap();
            assert_eq!(written.mutation, HostMutation::Confirmed);
            assert!(matches!(busy, Ok(HostMutation::Refused(_))));
            assert_eq!(early, Err(mpsc::RecvTimeoutError::Timeout));
            assert!(matches!(
                recv_within(&done, WAIT_CAP),
                Ok(InterruptOutcome::Stopped | InterruptOutcome::SentUnverified)
            ));
        });
        let world = core.world();
        assert_eq!(world.sessions[0].typed, ["붙여 넣는 글"]);
        assert_eq!(world.sessions[0].keys.len(), 2);
        assert!(matches!(
            world.sessions[0].keys[1].as_str(),
            "esc" | "escape"
        ));
    });
}

#[test]
fn cancel_pin_excludes_other_writes_until_it_is_consumed_or_dropped() {
    each(|core, running| {
        let input = running.permit(Mutation::Input).unwrap();
        assert!(!HostedRun::pin_cancel(running, Duration::from_millis(25)));
        drop(input);

        assert!(HostedRun::pin_cancel(running, Duration::ZERO));
        assert!(matches!(
            running.press(&[HostKey::CtrlU]),
            Ok(HostMutation::Refused(_))
        ));
        HostedRun::drop_pin(running);
        assert!(core.world().sessions[0].keys.is_empty());

        assert!(HostedRun::pin_cancel(running, Duration::ZERO));
        let mut stopped_commands = 0;
        assert_eq!(
            HostedRun::interrupt(running, None, &|| None, &mut stopped_commands),
            Ok(HostMutation::Confirmed)
        );
        assert_eq!(stopped_commands, 0);
        assert_eq!(
            running.press(&[HostKey::CtrlU]),
            Ok(HostMutation::Confirmed)
        );
        assert_eq!(core.world().sessions[0].keys.len(), 2);
    });
}

#[test]
fn a_core_that_answers_again_shows_its_session_running() {
    each_record(|core, record| {
        let read = end_reader(record).unwrap();
        core.reachable(false);
        assert!(matches!(read().reading, PaneReading::Unreadable(_)));
        core.reachable(true);
        let proof = read();
        assert!(
            matches!(proof.reading, PaneReading::Present { .. }) && !proof.ended,
            "{:?}",
            core.kind()
        );
    });
}

#[test]
fn a_program_that_ended_in_a_block_rex_left_open_is_gone() {
    each(|core, running| {
        if core.kind() != HostKind::Rex {
            return;
        }
        assert_eq!(running.liveness(), HostLiveness::Live);
        core.world().sessions[0].ended_in_open_block = true;
        let (host, session) = (running.host(), running.session());
        assert_eq!(host.liveness(session), HostLiveness::DeadOrAbsent);
        assert_eq!(live_process(host, session), Ok(None));
        assert_eq!(running.liveness(), HostLiveness::DeadOrAbsent);
        assert!(running.close().is_ok());
    });
}

#[test]
fn engine_usability_checks_the_list_command_and_bounds_failure_output() {
    use std::os::unix::fs::PermissionsExt;

    let directory = crate::config::runtime_root().unwrap();
    let script = directory.join("hc");
    let host = ServerProbe(HostKind::HerdrCore, None);
    let wait = Duration::from_secs(2);
    assert_eq!(host.list_response(wait), CoreEngineUsability::Absent);
    use_core_binary_for_test(script.clone(), script.clone());
    let probe = |body: &str, timeout| {
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        host.list_response(timeout)
    };
    assert_eq!(probe("test \"$*\" = ls", wait), CoreEngineUsability::Usable);
    assert_eq!(
        probe(
            "printf 'server rejected the list\\nplease check the socket\\n' >&2; exit 3",
            wait
        ),
        CoreEngineUsability::Unanswered(
            "server rejected the list\nplease check the socket\n".into()
        )
    );
    assert_eq!(
        probe("printf 'request failed\\n'; exit 1", wait),
        CoreEngineUsability::Unanswered("request failed\n".into())
    );
    assert_eq!(
        probe("printf 'token=fixture-only-value\\n' >&2; exit 1", wait),
        CoreEngineUsability::Unanswered("token=***\n".into())
    );
    let before = Instant::now();
    let timeout = probe("exec /bin/sleep 60", Duration::from_millis(100));
    assert_eq!(
        timeout,
        CoreEngineUsability::Unanswered("list command timed out".into())
    );
    assert!(before.elapsed() < Duration::from_secs(10));
    let large = probe("printf '%020000d' 0 >&2; exit 1", wait);
    let CoreEngineUsability::Unanswered(detail) = large else {
        panic!("{large:?}")
    };
    assert_eq!(
        detail,
        format!("{}\n[output truncated]", "0".repeat(16 * 1024))
    );
}

#[test]
fn install_reports_the_scripts_own_reason() {
    let wait = Duration::from_secs(5);
    assert_eq!(run_install("exit 0", wait), Ok(()));
    for host in HOSTS {
        if let EngineInstall::Run(script) = host.install {
            let failed = format!("curl() {{ echo offline >&2; return 6; }}; {script}");
            assert_eq!(run_install(&failed, wait), Err("offline\n".into()));
        }
    }
    assert_eq!(
        run_install("printf 'no network\\n' >&2; exit 4", wait),
        Err("no network\n".into())
    );
}

#[test]
fn hc_install_keeps_staging_in_the_isolated_tmpdir() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let tmp = root.path().join("isolated tmp");
    std::fs::create_dir(&tmp).unwrap();
    let mktemp = root.path().join("mktemp");
    std::fs::write(
        &mktemp,
        r#"#!/bin/sh
case "$2" in "$TMPDIR"/*) exec /usr/bin/mktemp "$@" ;; *) exit 1 ;; esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(mktemp, std::fs::Permissions::from_mode(0o700)).unwrap();
    let EngineInstall::Run(script) = registered(HostKind::HerdrCore).unwrap().install else {
        panic!("hc needs an installer")
    };
    let status = Command::new("/bin/sh")
        .env("TMPDIR", &tmp)
        .env(
            "PATH",
            std::env::join_paths([root.path(), Path::new("/bin")]).unwrap(),
        )
        .args([
            "-c",
            &format!("curl() {{ echo 'mktemp -d >/dev/null'; }}; {script}"),
        ])
        .status()
        .unwrap();
    assert!(status.success() && tmp.read_dir().unwrap().next().is_some());
}

#[test]
fn notices_exclude_input_and_close_and_never_follow_an_ambiguous_execution() {
    use crate::services::session_host::{adopted, restore_execution_fence, try_notice_fence};

    each_record(|_, record| {
        let endpoint = adopted::endpoint(record).unwrap();
        let nonce = &record.execution_nonce;
        let blocked = || {
            assert!(try_notice_fence(&endpoint, nonce, || panic!("notice started")).is_err());
        };
        blocked();
        assert!(restore_execution_fence(record));
        let running = CoreExecution::of(record).unwrap();
        let input = running.permit(Mutation::Input).unwrap();
        blocked();
        assert!(CoreExecution::of(record).unwrap().fence().is_err());
        drop(input);
        try_notice_fence(&endpoint, nonce, blocked).unwrap();
        drop(running.fence().unwrap());
        drop(running);
        assert!(restore_execution_fence(record));
        blocked();

        let mut next = record.clone();
        next.execution_nonce.push_str("-next");
        next.expected.as_mut().unwrap().binding_nonce = next.execution_nonce.clone();
        for state in [HostedState::Pending, HostedState::Retired] {
            next.state = state;
            assert!(!restore_execution_fence(&next));
        }
        next.state = HostedState::Bound;
        assert!(restore_execution_fence(&next));
        try_notice_fence(&endpoint, &next.execution_nonce, || ()).unwrap();
        next.location.as_mut().unwrap().pane_id.push_str("-other");
        assert!(restore_execution_fence(&next));
        assert!(
            try_notice_fence(&endpoint, &next.execution_nonce, || panic!(
                "ambiguous notice"
            ))
            .is_err()
        );
    });
}

#[test]
fn seven_rex_sessions_share_process_evidence_without_launching_a_reader() {
    let core = FakeCore::start(HostKind::Rex);
    core.world().pid = Some(std::process::id());
    let names: Vec<_> = (0..7).map(|i| core.open_outside(&i.to_string())).collect();
    let read = |name: &str| {
        let host = core.host();
        live_process(
            &*host,
            HostSessionRef {
                kind: host.kind(),
                name,
            },
        )
    };
    for name in &names {
        assert_eq!(
            read(name),
            Ok(Some(process_stamp(std::process::id()).unwrap()))
        );
    }
    let calls = core
        .world()
        .calls
        .iter()
        .filter(|m| *m == "com.superlogical.terminal.process")
        .count();
    let started = std::fs::read_dir(core.rex_binary().with_file_name("calls"))
        .unwrap()
        .count();
    assert_eq!((calls, started), (names.len(), 0));
    for state in ["working", "done"] {
        let tick = Instant::now();
        for (i, name) in names.iter().enumerate() {
            core.world().sessions[i].report(state);
            let host = core.host();
            let session = HostSessionRef {
                kind: host.kind(),
                name,
            };
            let (stamp, sample) = stamped(&*host, session, Some(tick)).unwrap().unwrap();
            assert_eq!(stamp.pid, std::process::id());
            let other = core.host().snapshot(session, Some(tick)).unwrap().unwrap();
            assert_eq!(other.foreground, Some(stamp.pid));
            assert_eq!(sample.status.unwrap().rests(), state == "done");
        }
    }
    let count = |method: &str| core.world().calls.iter().filter(|m| *m == method).count();
    assert_eq!(count("com.superlogical.terminal.process"), 3 * names.len());
    assert_eq!(count("com.superlogical.terminal.program_status"), 0);
    assert_eq!(count("session.attach"), names.len());
    core.world().restarts += 1;
    assert!(read(&names[0]).unwrap().is_some());
    core.reachable(false);
    assert!(read(&names[0]).is_err());
    core.reachable(true);
    assert!(read(&names[0]).unwrap().is_some());
    core.world().sessions[0].end(Some(0));
    assert_eq!(read(&names[0]), Ok(None));
}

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
fn a_program_that_took_the_place_of_the_recorded_one_gets_no_input() {
    each(|core, running| {
        core.world().pid = Some(std::os::unix::process::parent_id());
        let sent = running.submit("남의 화면").map(|ack| ack.mutation);
        let pressed = running.press(&[HostKey::Enter]);
        let stopped = HostedRun::interrupt(running);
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
fn a_session_core_is_never_asked_for_its_screen() {
    each_record(|_, record| {
        let captured = capture_execution(record, 10);
        assert!(matches!(
            captured,
            Some((_, Err(HostError::Unsupported(..))))
        ));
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

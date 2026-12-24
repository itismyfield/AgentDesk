//! One recorded execution on the session core that runs it, on either core.

use super::super::session_core_rig_tests::FakeCore;
use super::*;
use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};

fn each(check: impl Fn(&FakeCore, &CoreExecution)) {
    for (kind, channel) in [(HostKind::HerdrCore, "7583401"), (HostKind::Rex, "7583402")] {
        let core = FakeCore::start(kind);
        let owner = test_support::owner(channel);
        let mut record = test_support::record(&owner, "registry-test", HostedState::Bound);
        let _hosts = core.take_over(&mut record, &[]);
        check(&core, &CoreExecution::of(&record).unwrap());
    }
}

#[test]
fn a_session_rests_only_while_its_program_says_so() {
    each(|core, running| {
        for (status, rests) in [
            (None, false),
            (Some("working"), false),
            (Some("blocked"), false),
            (Some("idle"), true),
            (Some("done"), true),
        ] {
            core.world().sessions[0].status = status;
            assert_eq!(running.at_rest(), rests, "{:?} {status:?}", core.kind());
        }
        core.world().sessions[0].live = false;
        assert!(!running.at_rest(), "{:?}", core.kind());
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

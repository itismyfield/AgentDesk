#![cfg(unix)]

use super::*;

use super::test_support::{FakeTmux, cleared, refusals, take_exit_reason};

const NAME: &str = "adk-w2a-teardown-sink";

// Only a clearance for this very session, or a turn with no key, tears it down, and then
// in the order main used: audit probe, exit reason, kill.
#[test]
fn teardown_runs_only_for_its_own_clearance_or_an_unkeyed_turn() {
    let (_root, tmux) = FakeTmux::install_with_runtime_root(NAME);
    for (label, clearance) in [
        ("cleared", cleared(NAME)),
        ("unkeyed", TeardownClearance::unkeyed(None)),
    ] {
        assert_eq!(
            teardown_tmux(Some(&clearance), NAME, "test", "code", "why"),
            Ok(())
        );
        let calls = tmux.take_calls();
        let kill = calls.iter().position(|c| c.starts_with("kill-session"));
        let probe = calls.iter().position(|c| c.starts_with("list-panes"));
        assert!(
            probe.is_some() && probe < kill,
            "{label}: audit first: {calls:?}"
        );
        assert_eq!(
            calls.last().map(String::as_str),
            Some("reason-before-kill"),
            "{label}"
        );
        assert!(take_exit_reason(NAME), "{label}");

        let reported = report_tmux_death(Some(&clearance), NAME, "test", "code", "why", Some(7));
        assert_eq!(reported, Ok(()), "{label}");
        let calls = tmux.take_calls();
        assert!(
            calls.iter().any(|c| c.starts_with("capture-pane")),
            "{label}: {calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("kill-session")),
            "{label}"
        );
        assert!(
            !take_exit_reason(NAME),
            "{label}: a death report writes no exit reason"
        );
    }
    for (label, clearance) in refusals(NAME) {
        let torn = teardown_tmux(clearance.as_ref(), NAME, "test", "code", "why");
        assert!(
            torn.is_err_and(|e| e.contains("host guard kept")),
            "{label}"
        );
        let reported = report_tmux_death(clearance.as_ref(), NAME, "test", "code", "why", None);
        assert!(reported.is_err(), "{label}");
        assert_eq!(
            tmux.take_calls(),
            Vec::<String>::new(),
            "{label}: no audit, no kill"
        );
        assert!(!take_exit_reason(NAME), "{label}");
    }
}

#[test]
fn tmux_create_permit_only_admits_matching_tmux_judgement() {
    use crate::services::herdr_launch::HERDR_NOT_ADMITTED;
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::host_decision::HoldReason;
    use crate::services::session_host::thread_launch::{
        HerdrLaunchKind, ThreadLaunch, require_tmux_create_permit,
    };

    let endpoint = crate::config::session_hosts::ChannelEndpoint {
        key: "ep".into(),
        execution_node: "node".into(),
        socket_path: std::path::PathBuf::from("/tmp/herdr.sock"),
        herdr_home: std::path::PathBuf::from("/tmp/herdr-home"),
        herdr_session: "main".into(),
    };
    for denied in [
        ThreadLaunch::Herdr {
            endpoint: endpoint.clone(),
            kind: HerdrLaunchKind::Fresh,
        },
        ThreadLaunch::Herdr {
            endpoint,
            kind: HerdrLaunchKind::Bound,
        },
        ThreadLaunch::Hold(HoldReason::RelationUnresolved),
    ] {
        assert_eq!(
            denied.tmux_create_permit(Some(77), ProviderKind::Claude),
            Err(HERDR_NOT_ADMITTED)
        );
    }

    let permit = ThreadLaunch::Tmux
        .tmux_create_permit(Some(77), ProviderKind::Claude)
        .expect("Tmux launch issues permit");
    let clearance = TeardownClearance::refused("no row", Some(permit));
    assert!(
        require_tmux_create_permit(
            Some(clearance.create_permit()),
            Some(77),
            ProviderKind::Claude
        )
        .is_ok()
    );
    assert_eq!(
        require_tmux_create_permit(
            Some(clearance.create_permit()),
            Some(78),
            ProviderKind::Claude
        ),
        Err(HERDR_NOT_ADMITTED)
    );
    assert_eq!(
        require_tmux_create_permit(
            Some(clearance.create_permit()),
            Some(77),
            ProviderKind::Codex
        ),
        Err(HERDR_NOT_ADMITTED)
    );
    let denied_clearance = TeardownClearance::refused("held", None);
    assert_eq!(
        require_tmux_create_permit(
            Some(denied_clearance.create_permit()),
            Some(77),
            ProviderKind::Claude
        ),
        Err(HERDR_NOT_ADMITTED)
    );
}

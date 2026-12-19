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
        ("unkeyed", TeardownClearance::Unkeyed(None)),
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

#[tokio::test]
async fn a_herdr_or_held_turn_cannot_create_or_respawn_tmux() {
    use crate::services::provider::CancelToken;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_launch::turn_tmux_create_permit;
    let (root, tmux) = FakeTmux::install_with_runtime_root(NAME);
    let (parent, child) = (8_118_455, 8_118_456);
    let hosts = crate::config::session_hosts::force_for_test(Some("node"), &[(parent, "node")]);
    let relation = force_relation_for_test(child, Relation::Child { parent });
    for channel in [parent, child] {
        let permit =
            turn_tmux_create_permit(None, &ProviderKind::Claude, channel, Some(NAME)).await;
        assert!(permit.is_none());
        let denied = TeardownClearance::Unkeyed(permit);
        let result = crate::services::claude::tmux_tui_turn_for_tests(
            "/tmp",
            None,
            std::sync::Arc::new(CancelToken::new()),
            NAME,
            &denied,
            channel,
        );
        assert_eq!(result.unwrap_err(), HERDR_NOT_ADMITTED);
    }
    drop((relation, hosts));
    let held = TeardownClearance::Returned(None);
    let refused = TeardownClearance::require_tmux(Some(&held), Some(child), ProviderKind::Claude);
    assert_eq!(refused, Err(HERDR_NOT_ADMITTED));
    assert!(
        !tmux.take_calls().iter().any(
            |command| command.starts_with("new-session") || command.starts_with("respawn-pane")
        )
    );
    drop((tmux, root));
}

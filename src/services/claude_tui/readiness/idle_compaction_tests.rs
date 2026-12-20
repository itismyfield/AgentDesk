use super::*;
use crate::services::tui_turn_state::idle_compaction_tests::{end_turn, tail};

#[cfg(unix)]
#[path = "idle_compaction_safety_tests.rs"]
mod safety_tests;

#[cfg(unix)]
#[test]
fn idle_compaction_actual_preparation_submits_one_original() {
    use super::super::super::input::submission::tests::{ScriptedTmux, view};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    let tmux = ScriptedTmux::new(&view("", false));
    tmux.set_dead(false);
    r.append(end_turn());
    for record in tail() {
        r.append(record);
    }
    assert_eq!(r.send(), Ok(()));
    assert_eq!(tmux.sends(), ["load", "paste", "Enter"]);
    assert_eq!(tmux.body(), "one original");
}

#[test]
fn idle_compaction_proves_readiness_without_a_later_stop_hook() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let r = Rig::new();
    r.append(end_turn());
    for record in tail() {
        r.append(record);
    }
    let proof = observe(&r.session, Some(&r.path)).expect("completed reply stays ready");
    let reservation = reserve(proof).expect("same canonical tail can be reserved");
    assert!(reservation.current());
    reservation.not_sent();
}

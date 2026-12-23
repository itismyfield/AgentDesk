use crate::services::claude_compact_trigger::{
    clear_for_tmux_for_test, pane_still_disarmed_for_send_for_test, state_test_guard,
    tests::{armed_state, observe_and_decide, pane, threshold_for},
};

#[test]
fn compact_usage_caller_keeps_one_pending_across_busy_completion_and_duplicate_usage() {
    let _guard = state_test_guard();
    let pane = pane();
    let threshold = threshold_for(1_000_000);
    let first = observe_and_decide(&pane, 600_000, threshold).unwrap();
    assert_eq!(armed_state(&pane), Some(false));
    assert_eq!(observe_and_decide(&pane, 600_000, threshold), None);
    assert!(pane_still_disarmed_for_send_for_test(
        &pane, first, threshold
    ));

    assert_eq!(observe_and_decide(&pane, 1, threshold), None);
    assert_eq!(armed_state(&pane), Some(true));
    assert!(!pane_still_disarmed_for_send_for_test(
        &pane, first, threshold
    ));
    let next = observe_and_decide(&pane, 600_000, threshold).unwrap();
    assert_ne!(first, next);
    assert_eq!(observe_and_decide(&pane, 600_000, threshold), None);
    assert!(pane_still_disarmed_for_send_for_test(
        &pane, next, threshold
    ));
}

#[test]
fn compact_old_generation_cannot_release_a_recreated_cycle() {
    let _guard = state_test_guard();
    let pane = pane();
    let threshold = threshold_for(1_000_000);
    let old = observe_and_decide(&pane, 600_000, threshold).unwrap();
    clear_for_tmux_for_test(pane.tmux_session_name_for_test());
    assert_eq!(armed_state(&pane), None);
    let recreated = observe_and_decide(&pane, 600_000, threshold).unwrap();
    assert_ne!(old, recreated);
    assert!(!pane_still_disarmed_for_send_for_test(
        &pane, old, threshold
    ));
    assert!(pane_still_disarmed_for_send_for_test(
        &pane, recreated, threshold
    ));
    assert_eq!(observe_and_decide(&pane, 600_000, threshold), None);
}

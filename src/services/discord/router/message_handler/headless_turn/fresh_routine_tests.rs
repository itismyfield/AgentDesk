use adk_runtime::services::provider::ProviderKind;
use agentdesk::router_test_support::{
    fresh_routine_turn_for_test as fresh_routine_turn,
    persist_boundary_before_provider_clear_for_test as persist_boundary_before_provider_clear,
};
use serde_json::json;
use std::cell::RefCell;

#[test]
fn explicit_fresh_routine_is_fresh_for_every_channel_path() {
    assert!(fresh_routine_turn(Some(&json!({
        "routine_id": "routine-1",
        "is_dm": true,
        "execution_strategy": "fresh"
    }))));
    assert!(fresh_routine_turn(Some(&json!({
        "routine_id": "routine-1",
        "is_dm": false,
        "execution_strategy": "fresh"
    }))));
    assert!(fresh_routine_turn(Some(&json!({
        "routine_id": "routine-1",
        "execution_strategy": "fresh"
    }))));
}

// #3463's routine-name-first ordering is what keeps two routines on ONE
// agent apart after truncation. A DM routine inherits that ordering, so pin
// it here: same agent, different routine names, distinct tmux sessions even
// when the names are long enough to be truncated.
#[test]
fn two_dm_routines_on_one_agent_do_not_share_a_tmux_session() {
    let provider = ProviderKind::Claude;
    let first =
        provider.build_tmux_session_name("routine family-profile-probe-obujang-morning - obujang");
    let second =
        provider.build_tmux_session_name("routine family-profile-probe-obujang-evening - obujang");

    assert_ne!(
        first, second,
        "routine-name-first labels must survive the 44-char tmux truncation"
    );
}

#[tokio::test]
async fn fresh_routine_path_does_not_clear_provider_when_boundary_fails() {
    let events = RefCell::new(Vec::new());

    let result = persist_boundary_before_provider_clear(
        true,
        true,
        || async {
            events.borrow_mut().push("boundary");
            Err::<(), _>("persistence failed")
        },
        || async {
            events.borrow_mut().push("clear");
        },
    )
    .await;

    assert_eq!(result, Err("persistence failed"));
    assert_eq!(events.into_inner(), vec!["boundary"]);
}

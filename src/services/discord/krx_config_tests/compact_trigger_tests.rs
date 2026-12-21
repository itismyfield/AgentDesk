use crate::services::claude_compact_trigger::tests::{armed_state, pane, panes_is_empty};
#[cfg(unix)]
use crate::services::claude_compact_trigger::tests::{observe_and_decide, threshold_for};
use crate::services::claude_compact_trigger::*;
#[cfg(unix)]
use crate::services::claude_compact_trigger::{
    pane_still_disarmed_for_send_for_test as pane_still_disarmed_for_send,
    submit_under_composer_lock_for_test as submit_under_composer_lock,
};
#[cfg(unix)]
use crate::services::claude_tui::readiness::compact::Outcome;
use crate::services::discord::ManagedCompactTurnIdentity;
use crate::services::provider::ProviderKind;

#[test]
fn active_usage_missing_model_or_provenance_does_not_create_pane_state() {
    let _guard = state_test_guard();
    assert!(!observe_active_usage(
        ManagedCompactTurnIdentity::test_fixture(42, "managed-4631"),
        &ProviderKind::Claude,
        None,
        (Some(560_000), Some(0), Some(0)),
        50,
        300_000,
    ));
    assert!(panes_is_empty());
    assert!(!observe_active_usage(
        ManagedCompactTurnIdentity::test_fixture(42, "managed-4631"),
        &ProviderKind::Claude,
        Some("routed-sonnet[1m]"),
        (Some(560_000), Some(0), Some(0)),
        50,
        300_000,
    ));
    assert!(panes_is_empty());
}

#[test]
fn active_usage_rejects_partial_usage_before_creating_pane_state() {
    let _guard = state_test_guard();
    assert!(!observe_active_usage(
        ManagedCompactTurnIdentity::test_fixture(42, "managed-4631"),
        &ProviderKind::Claude,
        Some("routed-sonnet[1m]"),
        (Some(560_000), None, Some(0)),
        50,
        300_000,
    ));
    assert!(panes_is_empty());
}

#[test]
fn active_usage_non_claude_provider_does_not_create_pane_state() {
    let _guard = state_test_guard();
    assert!(!observe_active_usage(
        ManagedCompactTurnIdentity::test_fixture(42, "managed-4631"),
        &ProviderKind::Codex,
        Some("routed-sonnet[1m]"),
        (Some(560_000), Some(0), Some(0)),
        50,
        300_000,
    ));
    assert!(panes_is_empty());
}

#[cfg(unix)]
const LIVENESS: std::time::Duration = std::time::Duration::from_secs(10);

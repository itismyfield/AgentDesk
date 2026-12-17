//! #4361 test-isolation regression suite.
//!
//! Migrated out of the `inflight.rs` decomposition parent so its inline test
//! residue stays under the frozen `parent_test_residue` ceiling (#4267/#4269 —
//! raise the cap is forbidden; move the tests instead). These belong to the
//! `stall_recovery_tests` family: the CI `stall_recovery` filter still matches
//! their `…::stall_recovery_tests::flake_isolation_4361::…` path, and they reach
//! the shared fixtures (`build_synth_3358`, `build_inflight_for_guard_tests`,
//! `monotonic_3358_test_mutex`, `set_agentdesk_root_for_test`, the `_in_root`
//! helpers, …) through the parent module via `use super::*`.

use super::*;

/// #4361 regression plus #4775 replacement-boot contract: an ambient generation
/// change must be deterministic, but the immediate E -> E+1 successor is now the
/// intended DrainRestart consumer and must preserve the marker for recovery.
#[test]
fn planned_restart_marker_survives_immediate_replacement_generation_4361() {
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let temp = TempDir::new().unwrap();
    let _env_reset = set_agentdesk_root_for_test(temp.path());
    crate::services::discord::runtime_store::set_process_generation_for_tests(Some(7));

    let mut marker = build_inflight_for_guard_tests(ProviderKind::Claude, 321, 777);
    marker.set_restart_mode(InflightRestartMode::DrainRestart);
    assert_eq!(marker.restart_generation, Some(7));
    save_inflight_state_in_root(temp.path(), &marker).unwrap();

    crate::services::discord::runtime_store::set_process_generation_for_tests(Some(8));
    let replacement_rows = load_inflight_states_from_root(temp.path(), &ProviderKind::Claude);
    assert_eq!(replacement_rows.len(), 1);
    assert_eq!(
        replacement_rows[0].restart_mode,
        Some(InflightRestartMode::DrainRestart),
        "the immediate replacement must receive the planned-restart row"
    );

    crate::services::discord::runtime_store::set_process_generation_for_tests(Some(9));
    let skipped_successor_rows = load_inflight_states_from_root(temp.path(), &ProviderKind::Claude);
    assert!(
        skipped_successor_rows.is_empty(),
        "an unconsumed marker outside the immediate replacement window is stale"
    );
    crate::services::discord::runtime_store::set_process_generation_for_tests(None);
}

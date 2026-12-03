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

/// #4361 regression (DETERMINISTIC — no clock dependency): pins down the exact
/// mechanism of the parallel-only flake in
/// `synthetic_carry_forward_keeps_reclaim_monotonic_3358`.
///
/// The carried-birth re-claim is gated by `InflightTurnIdentity`, which
/// includes `started_at` — a 1-second-resolution `now_string()` stamp. The
/// historical flake minted the persisted row and the re-claim with TWO
/// independent `InflightTurnState::new` calls; when they straddled a wall-clock
/// second (parallel/loaded CI) their `started_at` diverged and the
/// identity-gated refresh rejected the "same turn" write, panicking the green
/// assertion (reproduced locally by inserting a >1s straddle between the two
/// births). This test reproduces the same rejection WITHOUT any timing race by
/// skewing `started_at` directly, and proves the same-identity re-claim is
/// accepted — so the "one shared birth" fix is provably load-bearing and any
/// future desync is caught here instead of on CI.
#[test]
fn carried_birth_reclaim_rejects_started_at_skew_4361() {
    let _serialized = monotonic_3358_test_mutex()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let _lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let temp = TempDir::new().unwrap();
    // Pin the observability runtime root to the tempdir (#3293 guard) so a
    // rejected re-claim's invariant record never resolves the live release root.
    let _env_reset = set_agentdesk_root_for_test(temp.path());
    let frontier: u64 = 2_838_484;

    // Persist one committed-frontier row (the same shape the green test writes).
    let mut on_disk = build_synth_3358(frontier);
    on_disk.full_response = "X".repeat(20_000);
    on_disk.response_sent_offset = 18_000;
    on_disk.last_offset = frontier;
    save_inflight_state_in_root(temp.path(), &on_disk).unwrap();

    // A re-claim that differs from the persisted row ONLY by `started_at` — the
    // exact residue of two `now_string()` stamps straddling a second. It is a
    // DIFFERENT identity, so the identity-gated refresh MUST reject it (return
    // false). This is the #4361 parallel flake, reproduced deterministically.
    let mut skewed = on_disk.clone();
    skewed.started_at = "1999-01-01 00:00:00".to_string();
    assert_ne!(
        skewed.started_at, on_disk.started_at,
        "the skew fixture must actually differ"
    );
    let skew_res = refresh_inflight_last_offset_if_matches_identity_in_root(
        temp.path(),
        &ProviderKind::Claude,
        321,
        &InflightTurnIdentity::from_state(&skewed),
        skewed.turn_start_offset,
        "/tmp/out.jsonl",
        Some(skewed.current_msg_id),
        frontier,
        RelayOwnerKind::Watcher,
    );
    assert!(
        !skew_res,
        "a started_at-skewed re-claim is a DIFFERENT identity and must be rejected (#4361 flake mechanism)"
    );

    // The SAME identity (started_at preserved, as the one-shared-birth fix
    // guarantees) IS accepted — a forward/equal watermark write, zero invariant
    // violation, offsets end at the committed frontier.
    let same_res = refresh_inflight_last_offset_if_matches_identity_in_root(
        temp.path(),
        &ProviderKind::Claude,
        321,
        &InflightTurnIdentity::from_state(&on_disk),
        on_disk.turn_start_offset,
        "/tmp/out.jsonl",
        Some(on_disk.current_msg_id),
        frontier,
        RelayOwnerKind::Watcher,
    );
    assert!(
        same_res,
        "the same-identity re-claim (shared started_at) must be accepted"
    );
    let loaded = load_inflight_states_from_root(temp.path(), &ProviderKind::Claude);
    assert_eq!(loaded.len(), 1);
    assert_eq!(
        loaded[0].last_offset, frontier,
        "the accepted re-claim keeps last_offset at the committed frontier"
    );
}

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

//! Real completion and stamp writers preserve coordinate authority and reject stale sources.
//! Rows without a coordinate group keep their existing serialization and progress semantics.

use super::coordinate_replay::{CoordinateChange, CoordinateRmwOutcome};
use super::coordinate_replay_tests::{CHANNEL, change, install, legacy_row, load, row_path, seed};
use super::identity_gate::runtime_stamp::stamp_runtime_handoff_if_matches_identity_in_root;
use super::*;
use crate::services::discord::inflight::model::{CoordinateInstallPhase, RawTurnWitness};

#[test]
fn stale_completion_keeps_a_released_hold_released_and_the_new_source_cursor() {
    let root = tempfile::tempdir().unwrap();
    let channel = CHANNEL + 10;
    seed(root.path(), &legacy_row(channel));
    let prepare = CoordinateChange::Prepare {
        install_id: "install-1".to_string(),
        raw: RawTurnWitness {
            path: "/raw/rollout.jsonl".to_string(),
            file_identity: (1, 2),
            session_id: "session-5925".to_string(),
            native_turn_id: "turn-5925".to_string(),
            turn_start: 100,
            prefix_record_end: 300,
            prefix_len: 11,
        },
    };
    assert_eq!(
        change(root.path(), channel, prepare),
        CoordinateRmwOutcome::Saved
    );
    // A completion snapshot from the prior source: pending hold, old cursor, old terminal flag.
    let mut stale = load(root.path(), channel);
    stale.full_response.push_str(" TAIL");
    stale.last_offset = 90;
    stale.terminal_delivery_committed = true;
    let install = CoordinateChange::Install {
        install_id: "install-1".to_string(),
        installed: super::coordinate_replay_tests::installed_witness(),
    };
    assert_eq!(
        change(root.path(), channel, install),
        CoordinateRmwOutcome::Saved
    );
    assert_eq!(
        change(root.path(), channel, CoordinateChange::Release),
        CoordinateRmwOutcome::Saved
    );

    let identity = InflightTurnIdentity::from_state(&stale);
    assert_eq!(
        save_inflight_state_if_matches_identity_in_root(root.path(), &stale, &identity, None),
        GuardedSaveOutcome::Saved
    );
    let durable = load(root.path(), channel);
    assert_eq!(
        durable.replay_hold_reasons,
        ["receipt 9 held"],
        "no coordinate hold returns"
    );
    assert_eq!(
        durable
            .legacy_replay_coordinate
            .as_ref()
            .map(|marker| marker.phase),
        Some(CoordinateInstallPhase::Installed)
    );
    assert_eq!(
        durable.full_response, "FROZEN BODY TAIL",
        "prefix-compatible body progress stays"
    );
    assert_eq!(
        durable.last_offset, 0,
        "the prior source cursor is not merged into the new namespace"
    );
    assert!(
        !durable.terminal_delivery_committed,
        "the prior source terminal flag is not merged"
    );
}

#[test]
fn a_stale_runtime_stamp_cannot_move_the_installed_source() {
    let root = tempfile::tempdir().unwrap();
    let channel = CHANNEL + 11;
    let stale = seed(root.path(), &legacy_row(channel));
    let installed = install(root.path(), channel);
    let path = row_path(root.path(), channel);
    let before = fs::read(&path).unwrap();

    let identity = InflightTurnIdentity::from_state(&stale);
    assert_eq!(
        stamp_runtime_handoff_if_matches_identity_in_root(root.path(), &stale, &identity, "test"),
        GuardedSaveOutcome::AuthorityPinned
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "the prior source's output path and cursor must not be stamped over the install"
    );

    let mut current = installed.clone();
    current.current_tool_line = Some("tool".to_string());
    assert_eq!(
        stamp_runtime_handoff_if_matches_identity_in_root(
            root.path(),
            &current,
            &InflightTurnIdentity::from_state(&current),
            "test"
        ),
        GuardedSaveOutcome::Saved
    );
    let durable = load(root.path(), channel);
    assert_eq!(durable.current_tool_line.as_deref(), Some("tool"));
    assert_eq!(durable.output_path, installed.output_path);
}

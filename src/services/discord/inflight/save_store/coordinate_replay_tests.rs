//! The coordinate replay RMW is the only writer of the coordinate group, re-checks its plan under
//! the lock, and general writers can neither add, drop nor resurrect that group.

use super::coordinate_replay::{
    CoordinateChange, CoordinateExpectation, CoordinateRmwOutcome, apply_coordinate_change,
};
use super::*;
use crate::services::discord::inflight::episode_guard::lock_inflight_episode_in_root;
use crate::services::discord::inflight::model::{InstalledSourceWitness, RawTurnWitness};

pub(super) const CHANNEL: u64 = 5_925_100;

/// A Watcher-owned missing-normalized Codex row with a nonzero prior normalized cursor.
pub(super) fn legacy_row(channel_id: u64) -> InflightTurnState {
    let mut state = InflightTurnState::new(
        ProviderKind::Codex,
        channel_id,
        None,
        7,
        5_925_001,
        5_925_002,
        "prompt".to_string(),
        Some("session-5925".to_string()),
        Some("tmux-5925".to_string()),
        Some("/missing/5925/normalized.jsonl".to_string()),
        None,
        40,
    );
    state.turn_start_offset = Some(0);
    state.turn_nonce = Some("nonce-5925".to_string());
    state.native_turn_id = Some("turn-5925".to_string());
    state.full_response = "FROZEN BODY".to_string();
    state.response_sent_offset = 7;
    state.last_watcher_relayed_offset = Some(40);
    state.set_relay_owner_kind(RelayOwnerKind::Watcher);
    state.replay_hold_reasons = vec!["receipt 9 held".to_string()];
    state
}

pub(super) fn row_path(root: &Path, channel_id: u64) -> PathBuf {
    inflight_state_path(root, &ProviderKind::Codex, channel_id)
}

pub(super) fn load(root: &Path, channel_id: u64) -> InflightTurnState {
    load_inflight_state_unlocked(&row_path(root, channel_id)).expect("durable row")
}

pub(super) fn seed(root: &Path, state: &InflightTurnState) -> InflightTurnState {
    save_inflight_state_in_root(root, state).expect("seed row");
    load(root, state.channel_id)
}

fn raw_witness() -> RawTurnWitness {
    RawTurnWitness {
        path: "/raw/rollout.jsonl".to_string(),
        file_identity: (1, 2),
        session_id: "session-5925".to_string(),
        native_turn_id: "turn-5925".to_string(),
        turn_start: 100,
        prefix_record_end: 300,
        prefix_len: 11,
    }
}

pub(super) fn installed_witness() -> InstalledSourceWitness {
    InstalledSourceWitness {
        output_path: "/managed/5925/normalized.jsonl".to_string(),
        file_identity: (3, 4),
        generation_mtime_ns: 77,
    }
}

pub(super) fn change(
    root: &Path,
    channel_id: u64,
    change: CoordinateChange,
) -> CoordinateRmwOutcome {
    let durable = load(root, channel_id);
    let expected = CoordinateExpectation::of(&durable).expect("named episode");
    let mut locked = lock_inflight_episode_in_root(
        root,
        &ProviderKind::Codex,
        channel_id,
        &InflightEpisodePin::from_state(&durable),
    )
    .expect("exact episode lock");
    let outcome = apply_coordinate_change(&mut locked, &expected, change);
    if outcome == CoordinateRmwOutcome::Saved {
        assert!(
            InflightEpisodePin::from_state(locked.state()).matches_state(&load(root, channel_id)),
            "the lock holder adopts the persisted row, so its rebuilt pin names the durable episode"
        );
    }
    outcome
}

/// Prepare then Install through the RMW; returns the durable row after the install.
pub(super) fn install(root: &Path, channel_id: u64) -> InflightTurnState {
    let prepare = CoordinateChange::Prepare {
        install_id: "install-1".to_string(),
        raw: raw_witness(),
    };
    assert_eq!(
        change(root, channel_id, prepare),
        CoordinateRmwOutcome::Saved
    );
    let install = CoordinateChange::Install {
        install_id: "install-1".to_string(),
        installed: installed_witness(),
    };
    assert_eq!(
        change(root, channel_id, install),
        CoordinateRmwOutcome::Saved
    );
    load(root, channel_id)
}

#[test]
fn general_writes_cannot_add_drop_or_resurrect_the_coordinate_group() {
    let root = tempfile::tempdir().unwrap();
    let channel = CHANNEL + 2;
    let unmarked = seed(root.path(), &legacy_row(channel));
    let path = row_path(root.path(), channel);
    let general_write = |snapshot: &InflightTurnState| {
        let durable = load(root.path(), channel);
        let mut locked = lock_inflight_episode_in_root(
            root.path(),
            &ProviderKind::Codex,
            channel,
            &InflightEpisodePin::from_state(&durable),
        )
        .unwrap();
        locked.persist_verified_under_guard(snapshot, "test general write")
    };

    // Adding: a general snapshot carrying a coordinate hold.
    let mut adds = unmarked.clone();
    adds.replay_hold_reasons
        .push("p5925_coordinate:pending".to_string());
    let before = fs::read(&path).unwrap();
    assert_eq!(general_write(&adds), GuardedSaveOutcome::AuthorityPinned);
    assert_eq!(
        fs::read(&path).unwrap(),
        before,
        "refused general write leaves bytes untouched"
    );

    // Dropping: a pre-install snapshot written over the installed row.
    let installed = install(root.path(), channel);
    let before = fs::read(&path).unwrap();
    assert_eq!(
        general_write(&unmarked),
        GuardedSaveOutcome::AuthorityPinned
    );
    assert_eq!(fs::read(&path).unwrap(), before);

    // Resurrecting: a released hold coming back with a snapshot taken before the release.
    assert_eq!(
        change(root.path(), channel, CoordinateChange::Release),
        CoordinateRmwOutcome::Saved
    );
    let before = fs::read(&path).unwrap();
    assert_eq!(
        general_write(&installed),
        GuardedSaveOutcome::AuthorityPinned
    );
    assert_eq!(fs::read(&path).unwrap(), before);

    // Keeping the group as it is remains an ordinary write.
    let mut progress = load(root.path(), channel);
    progress.full_response.push_str(" TAIL");
    assert_eq!(general_write(&progress), GuardedSaveOutcome::Saved);
    let durable = load(root.path(), channel);
    assert_eq!(durable.full_response, "FROZEN BODY TAIL");
    assert!(durable.coordinate_group_eq(&progress));
}

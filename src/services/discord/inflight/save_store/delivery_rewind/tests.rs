use super::*;

struct Fixture {
    _root: tempfile::TempDir,
    root: PathBuf,
    path: PathBuf,
    row: InflightTurnState,
}

impl Fixture {
    fn new(owner: RelayOwnerKind) -> Self {
        let root = tempfile::tempdir().unwrap();
        let runtime_root = root.path().to_path_buf();
        let mut row = InflightTurnState::new(
            ProviderKind::Claude,
            41_249_001,
            None,
            7,
            11,
            12,
            "relay".into(),
            Some("session".into()),
            Some("rewind-test".into()),
            Some("/tmp/rewind-output".into()),
            None,
            8,
        );
        row.started_at = "2000-01-01 00:00:00".into();
        row.updated_at = row.started_at.clone();
        row.turn_nonce = Some("rewind-owner-cas".into());
        row.born_generation = 1;
        row.save_generation = 3;
        row.full_response = "durable delivered body".into();
        row.response_sent_offset = row.full_response.len();
        row.status_message_id = Some(91);
        row.set_relay_owner_kind(owner);
        let path = inflight_state_path(&runtime_root, &ProviderKind::Claude, row.channel_id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        Self {
            _root: root,
            root: runtime_root,
            path,
            row,
        }
    }

    fn seed(&self, row: &InflightTurnState) -> Vec<u8> {
        self.seed_raw(serde_json::to_value(row).unwrap())
    }

    fn seed_raw(&self, mut raw: serde_json::Value) -> Vec<u8> {
        raw["herdr_before_start_stop"] = serde_json::json!({
            "protocol": 1,
            "kind": "unsubmitted_before_start_stop",
            "turn_nonce": "rewind-owner-cas",
            "admitted_generation": 2,
            "basis": "no_attempt",
            "notice": "pending",
            "future": {"nested": [1, null]}
        });
        let bytes = serde_json::to_vec_pretty(&raw).unwrap();
        crate::services::discord::runtime_store::atomic_write(
            &self.path,
            std::str::from_utf8(&bytes).unwrap(),
        )
        .unwrap();
        bytes
    }

    fn loaded(&self) -> InflightTurnState {
        load_inflight_state_unlocked(&self.path).unwrap()
    }

    fn desired(&self) -> InflightTurnState {
        let mut desired = self.row.clone();
        desired.full_response = "stale error guidance".into();
        desired.response_sent_offset = 0;
        desired.last_offset = 12;
        desired.set_relay_owner_kind(RelayOwnerKind::None);
        desired
    }
}

#[test]
fn terminal_reset_preserves_matching_bridge_authority() {
    let f = Fixture::new(RelayOwnerKind::None);
    let mut durable = f.row.clone();
    durable.save_generation += 5;
    durable.status_message_id = Some(92);
    f.seed(&durable);
    let desired = f.desired();

    assert!(
        save_inflight_delivery_rewind_if_matches_identity_in_root(
            &f.root,
            &desired,
            StreamRelayAuthority::from_state(&f.row),
            InflightDeliveryRewindReason::TerminalErrorReset,
        )
        .unwrap()
    );
    let updated = f.loaded();
    assert_eq!(updated.full_response, desired.full_response);
    assert_eq!(updated.response_sent_offset, 0);
    assert_eq!(updated.last_offset, desired.last_offset);
    assert_eq!(updated.status_message_id, durable.status_message_id);
    assert_eq!(updated.save_generation, durable.save_generation + 1);
    assert_eq!(updated.effective_relay_owner_kind(), RelayOwnerKind::None);
}

#[test]
fn rewind_observes_owner_after_lock_contention() {
    use crate::services::discord::inflight::store::boot_observation::Probe;
    use std::sync::mpsc::{self, TryRecvError};
    use std::time::{Duration, Instant};

    let f = Fixture::new(RelayOwnerKind::Watcher);
    f.seed(&f.row);
    let lock = lock_inflight_state_path(&f.path).unwrap();
    let (_release, latch) = tokio::sync::oneshot::channel();
    let probe = Probe::new(f.root.clone(), latch);
    let root = f.root.clone();
    let desired = f.desired();
    let expected_owner = StreamRelayAuthority::from_state(&f.row);
    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let result = save_inflight_delivery_rewind_if_matches_identity_in_root(
            &root,
            &desired,
            expected_owner,
            InflightDeliveryRewindReason::MissingWatcherReclaim,
        );
        sender.send(result).unwrap();
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let observed = loop {
        let attempts = probe
            .counts()
            .sources
            .get(&f.path)
            .copied()
            .unwrap_or_default();
        if attempts[0] == 1 {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::yield_now();
    };
    assert!(matches!(receiver.try_recv(), Err(TryRecvError::Empty)));
    let mut durable = f.row.clone();
    durable.set_relay_owner_kind(RelayOwnerKind::StandbyRelay);
    durable.full_response = "third owner delivery frontier".into();
    durable.response_sent_offset = 6;
    durable.save_generation += 1;
    let before = f.seed(&durable);
    drop(lock);

    let result = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.join().unwrap();
    assert!(observed, "worker never attempted the held canonical lock");
    assert!(
        !result.unwrap(),
        "rewind must compare the post-lock durable owner"
    );
    assert_eq!(fs::read(&f.path).unwrap(), before);
}

#[test]
fn rewind_rejects_rebind_owner_without_writing() {
    let f = Fixture::new(RelayOwnerKind::None);
    let desired = f.desired();
    let mut rebound = f.row.clone();
    rebound.set_relay_owner_kind(RelayOwnerKind::Watcher);
    let before = f.seed(&rebound);

    assert!(
        !save_inflight_delivery_rewind_if_matches_identity_in_root(
            &f.root,
            &desired,
            StreamRelayAuthority::from_state(&f.row),
            InflightDeliveryRewindReason::TerminalErrorReset,
        )
        .unwrap(),
        "a same-identity rebind must reject the stale bridge rewind"
    );
    assert_eq!(fs::read(&f.path).unwrap(), before);
}

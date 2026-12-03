use super::*;
use crate::services::tui_o::store::agy_spool::{AgyReservation, AgySpool, Failure};
use std::io::Write;
use uuid::Uuid;

const TARGET: AgyTarget = AgyTarget {
    destination: 43,
    logical_channel: 41,
};
const MESSAGE: u64 = 61;

fn reserve(root: &Path, message: u64) -> AgySpool {
    AgySpool::reserve(
        root,
        AgyReservation {
            destination: TARGET.destination,
            logical_channel: TARGET.logical_channel,
            message,
            nonce: Uuid::new_v4(),
            session_key: "fixture",
            writer_generation: NonZeroU64::MIN,
            resume: None,
        },
    )
    .unwrap()
}

fn owned_gate() -> Arc<OwnershipGate> {
    let gate = Arc::new(OwnershipGate::default());
    gate.acquired();
    gate
}

fn start(root: &Path, gate: &Arc<OwnershipGate>) -> AgyShadowHost {
    AgyShadowHost::start(root.to_owned(), TARGET, Arc::clone(gate))
        .unwrap()
        .unwrap()
}

#[test]
fn agy_shadow_missing_known_spool_is_debt_after_restart() {
    let root = tempfile::tempdir().unwrap();
    reserve(root.path(), MESSAGE).fail(Failure::Spawn).unwrap();
    let gate = owned_gate();
    let host = start(root.path(), &gate);
    let turns = host.restore(&BTreeMap::new()).unwrap();
    let prior = BTreeMap::from([(MESSAGE, turns[0].frontier.clone())]);
    fs::remove_file(&turns[0].frontier.path).unwrap();
    gate.acquired();
    assert!(start(root.path(), &gate).adopt(&prior, true).is_err());
}

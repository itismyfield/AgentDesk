use super::*;
use crate::services::tui_o::store::agy_spool::{AgyReservation, AgySpool, Failure};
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
fn agy_shadow_restart_resolves_one_owner_and_fences_retired_child() {
    let root = tempfile::tempdir().unwrap();
    let gate = owned_gate();
    let first = start(root.path(), &gate);
    assert!(first.adopt(&BTreeMap::new(), false).unwrap().0.is_none());
    let first_permit = first.adopt(&BTreeMap::new(), true).unwrap().0.unwrap();
    assert_eq!(first.body_owner(), Some(AgyBodyOwner::Legacy));

    gate.uncertain();
    assert!(first.restore(&BTreeMap::new()).is_err());
    assert_eq!(first.body_owner(), None);
    gate.reacquired().unwrap();
    let next = start(root.path(), &gate);
    let permit = next.adopt(&BTreeMap::new(), true).unwrap().0.unwrap();
    assert_ne!(first_permit, permit);
    assert!(
        !next
            .retire_child(first_permit, &BTreeMap::new(), |_| true)
            .unwrap()
    );
    assert_eq!(next.body_owner(), Some(AgyBodyOwner::Legacy));

    let mut spool = reserve(root.path(), MESSAGE);
    assert!(
        !next
            .retire_child(permit, &BTreeMap::new(), |_| true)
            .unwrap()
    );
    spool.done(Uuid::new_v4(), "settled").unwrap();
    let retired = next
        .retire_child(permit, &BTreeMap::new(), |turn| turn.key.id == MESSAGE)
        .unwrap();
    assert!(retired);
    assert_eq!(next.body_owner(), Some(AgyBodyOwner::Retired));

    reserve(root.path(), MESSAGE + 1)
        .done(Uuid::new_v4(), "late")
        .unwrap();
    assert!(next.restore(&BTreeMap::new()).is_err());
    assert!(replay(root.path(), TARGET, MESSAGE + 1, None).is_err());
    let restarted = start(root.path(), &owned_gate());
    assert_eq!(restarted.body_owner(), Some(AgyBodyOwner::Retired));
    assert!(restarted.adopt(&BTreeMap::new(), true).is_err());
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

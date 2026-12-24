use super::*;
use serde_json::json;

fn item(id: u64) -> PendingQueueItem {
    serde_json::from_value(json!({"author_id":id,"message_id":id,"channel_id":7787991,"text":format!("raw {id}"),"queued_generation":1})).unwrap()
}
fn claim(owner: &mut Owner) -> (Front, u64) {
    let front = owner.front().unwrap();
    owner.grant_front(&front).unwrap();
    owner.claim_turn(front.1.message_id, &front).unwrap();
    (front, owner.claim_number())
}
fn queue_dir() -> tempfile::TempDir {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}
fn owner(path: std::path::PathBuf) -> Owner {
    let mut owner = Owner::adopt(path, "start-failure".into()).unwrap();
    owner.enqueue_fixture(&item(7787901)).unwrap();
    owner.enqueue_fixture(&item(7787902)).unwrap();
    owner
}
#[test]
fn first_failure_retries_and_second_retains() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let temp = queue_dir();
    let mut owner = owner(temp.path().join("q.json"));
    let (front, n) = claim(&mut owner);
    assert_eq!(
        owner
            .start_failed(
                &front,
                n,
                std::slice::from_ref(&front.1),
                StartFailureKind::Opaque,
                "first"
            )
            .unwrap(),
        Some(false)
    );
    assert!(owner.snapshot.retained_inputs.is_empty());
    assert_eq!(
        owner
            .start_failed(
                &front,
                n,
                std::slice::from_ref(&front.1),
                StartFailureKind::Opaque,
                "duplicate"
            )
            .unwrap(),
        None
    );
    let (front, n) = claim(&mut owner);
    assert_eq!(
        owner
            .start_failed(
                &front,
                n,
                std::slice::from_ref(&front.1),
                StartFailureKind::Opaque,
                "different second error"
            )
            .unwrap(),
        Some(true)
    );
    assert_eq!(owner.front().unwrap().1.message_id, 7787902);
    let retained = &owner.snapshot.retained_inputs[0];
    assert!(retained.input.attempt.is_none());
    assert!(matches!(
        retained.disposition,
        Some(RetainedDisposition::KnownNotSent)
    ));
    assert!(owner.requeue_known_not_sent().unwrap().is_empty());
    assert_eq!(owner.snapshot.retained_inputs.len(), 1);
}

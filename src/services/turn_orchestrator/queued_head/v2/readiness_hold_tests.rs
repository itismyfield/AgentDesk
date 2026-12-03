use super::*;
use serde_json::json;

fn item(id: u64, author: u64) -> PendingQueueItem {
    serde_json::from_value(
        json!({"author_id":author,"message_id":id,"source_message_ids":[id],
        "channel_id":7788001,"text":format!("body {id}"),"queued_generation":1,"merge_consecutive":true}),
    )
    .unwrap()
}
fn owner(dir: &tempfile::TempDir, items: &[(u64, u64)]) -> Owner {
    let mut owner = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
    for (id, author) in items {
        owner.enqueue_fixture(&item(*id, *author)).unwrap();
    }
    owner
}
fn queue_dir() -> tempfile::TempDir {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

#[test]
fn an_identity_hold_no_ready_read_ends_is_refused_unsent_at_its_due() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(6, 7)]);
    let front = owner.front().unwrap();
    let hold = owner.hold_identity(&front, "identity", 1_000).unwrap();
    assert_eq!(owner.settle_due(), Some(11_000));
    owner.tick(10_999).unwrap();
    assert!(is_front(&owner.front().unwrap(), &front));
    owner.tick(11_000).unwrap();
    assert!(owner.front().is_none());
    let refused = &owner.snapshot.refused_fronts;
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].input.identity, hold.identity);
    assert_eq!(refused[0].reason, "readiness_deadline: identity");
    assert!(owner.snapshot.readiness_holds.is_empty());
}

#[test]
fn a_legacy_readiness_hold_without_members_can_only_refuse_its_front() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = owner(&dir, &[(8, 7), (9, 7)]);
    owner
        .hold_readiness(&owner.front().unwrap(), "idle_evidence_pending", 1_000)
        .unwrap();
    let mut old = owner.json().unwrap();
    old["readiness_holds"][0]
        .as_object_mut()
        .unwrap()
        .remove("members")
        .unwrap();
    owner.commit(serde_json::from_value(old).unwrap()).unwrap();
    drop(owner);

    let mut recovered = Owner::adopt(dir.path().join("q.json"), "readiness".into()).unwrap();
    assert_eq!(recovered.settle_due(), Some(11_000));
    assert!(recovered.followers().is_empty());
    recovered.tick(11_000).unwrap();
    assert_eq!(recovered.front().unwrap().1.message_id, 9);
    assert_eq!(recovered.snapshot.refused_fronts[0].members.len(), 1);
}

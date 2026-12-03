use super::retry_wait::{RetryCause, RetryWait};
use super::retry_wait_test_support::assert_original_and_ticket_kept;
use super::source_admission::Custody;
use super::*;
use crate::config::TestRuntimeRootGuard;
use serde_json::json;

fn item(id: u64) -> PendingQueueItem {
    serde_json::from_value(
        json!({"author_id":7,"message_id":id,"source_message_ids":[id],
        "channel_id":7788002,"text":format!("original {id}"),"queued_generation":1}),
    )
    .unwrap()
}

fn queue_dir() -> tempfile::TempDir {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root().unwrap();
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn adopt(dir: &tempfile::TempDir) -> Owner {
    Owner::adopt(dir.path().join("q.json"), "retry-wait".into()).unwrap()
}

/// Admits `id` under its own ticket, as a person's input arrives.
fn admit(owner: &mut Owner, id: u64) {
    let ticket = Ticket::new(&format!("retry-{id}")).unwrap();
    Custody::with_ticket(&item(id), ticket)
        .advance(owner)
        .unwrap();
}

fn claim(owner: &mut Owner) -> (Front, u64) {
    let front = owner.front().unwrap();
    assert!(owner.grant_front(&front).unwrap());
    owner.claim_turn(front.1.message_id, &front).unwrap();
    (front, owner.claim_number())
}

/// The current claim's refusal as `cause` at `now`; returns the wait number it was given.
fn refuse(owner: &mut Owner, cause: RetryCause, now: u64) -> u64 {
    let (front, number) = claim(owner);
    let entered = owner.enter_retry_wait_claimed((&front, number), cause, now);
    entered.unwrap().expect("the current claim enters the wait")
}

fn unstarted(nonce: &str) -> RetryCause {
    RetryCause::PendingUnstarted {
        nonce: nonce.into(),
    }
}

fn wait(owner: &Owner) -> RetryWait {
    owner.snapshot.retry.wait.clone().expect("a retry wait")
}

#[test]
fn stale_callback_double_fire_does_not_bump_attempts() {
    let _root = TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    admit(&mut owner, 4);
    let first = refuse(&mut owner, unstarted("n"), 0);
    for at in [30_000, 30_000, 900_000] {
        owner.tick(at).unwrap();
    }
    assert_eq!(wait(&owner).attempts, 1, "one due, consumed once");
    assert!(
        !owner.release_retry_wait(4, first).unwrap(),
        "already disarmed"
    );
    let second = refuse(&mut owner, unstarted("n"), 1_000_000);
    assert!(second > first);
    assert!(!owner.release_retry_wait(4, first).unwrap());
    assert_eq!((wait(&owner).attempts, wait(&owner).armed), (1, true));
}

#[test]
fn restored_wait_keeps_attempts_and_consumes_overdue_once() {
    let _root = TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    admit(&mut owner, 10);
    refuse(&mut owner, unstarted("n"), 0);
    owner.tick(30_000).unwrap();
    refuse(&mut owner, unstarted("n"), 40_000);
    drop(owner);
    let mut owner = adopt(&dir);
    assert_eq!(wait(&owner).attempts, 1);
    owner.tick(5_000_000).unwrap();
    owner.tick(5_000_001).unwrap();
    assert_eq!((wait(&owner).attempts, wait(&owner).armed), (2, false));
}

#[test]
fn stale_claim_cannot_request_auto_terminate() {
    let _root = TestRuntimeRootGuard::new();
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    admit(&mut owner, 21);
    refuse(&mut owner, unstarted("n1"), 0);
    owner.tick(30_000).unwrap();
    let (front, stale) = claim(&mut owner);
    let named = Some("n1".to_string());
    assert_eq!(owner.never_started_close_claimed((&front, stale)), named);
    owner.revoke_front();
    assert_eq!(owner.never_started_close_claimed((&front, stale)), None);
    let (front, current) = claim(&mut owner);
    assert_eq!(owner.never_started_close_claimed((&front, stale)), None);
    assert_eq!(owner.never_started_close_claimed((&front, current)), named);
    assert!(!owner.end_never_started_wait(&front, "n2").unwrap());
    assert!(owner.end_never_started_wait(&front, "n1").unwrap());
    assert_eq!(owner.never_started_close_claimed((&front, current)), None);
    assert!(owner.claimed(front.1.message_id, &front), "the claim stays");
    assert_original_and_ticket_kept(&owner, &front);
}

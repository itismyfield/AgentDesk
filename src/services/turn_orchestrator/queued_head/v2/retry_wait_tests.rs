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

#[test]
fn a_host_retry_cap_survives_restart_and_changed_nonce_without_losing_the_next_input() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tracing_subscriber::prelude::*;

    struct Warnings(Arc<AtomicUsize>);
    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Warnings {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target().ends_with("::retry_wait")
                && *event.metadata().level() == tracing::Level::WARN
                && event.metadata().fields().field("alarm").is_some()
            {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    crate::logging::test_capture::pin_callsite_interest();
    let alarms = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(Warnings(alarms.clone()));
    tracing::subscriber::with_default(subscriber, || {
        let _root = TestRuntimeRootGuard::new();
        let dir = queue_dir();
        let mut owner = adopt(&dir);
        admit(&mut owner, 31);
        admit(&mut owner, 32);
        for i in 0..5 {
            let at = i * 30_000;
            if i == 0 || i == 3 {
                for _ in 0..2 {
                    let (front, _) = claim(&mut owner);
                    assert!(owner.retry_idle_observer(&front, at, true).unwrap());
                }
            }
            let nonce = format!("execution-{i}");
            refuse(&mut owner, unstarted(&nonce), at);
            owner.tick(at + 30_000).unwrap();
            let (front, number) = claim(&mut owner);
            assert_eq!(front.1.message_id, 31);
            assert_eq!(
                owner
                    .never_started_close_claimed((&front, number))
                    .as_deref(),
                Some(nonce.as_str())
            );
            assert!(owner.end_never_started_wait(&front, &nonce).unwrap());
            assert!(owner.snapshot.retry.wait.is_none());
            assert_eq!(owner.never_started_close_claimed((&front, number)), None);
            assert!(!owner.end_never_started_wait(&front, &nonce).unwrap());
            drop(owner);
            owner = adopt(&dir);
            assert_eq!(
                owner
                    .snapshot
                    .retry
                    .host_retries
                    .as_ref()
                    .map(|budget| u64::from(budget.issued)),
                Some(i + 1)
            );
        }
        let (front, number) = claim(&mut owner);
        assert_eq!(
            owner.enter_retry_wait_claimed((&front, number), RetryCause::RootRecoveryHeld, 160_000),
            Ok(None)
        );
        assert!(!owner.claimed(31, &front));
        assert_eq!(owner.snapshot.retained_inputs.len(), 1);
        let retained = &owner.snapshot.retained_inputs[0];
        assert_eq!(retained.input.original.text, "original 31");
        assert!(retained.input.attempt.is_none());
        assert!(!retained.notice.enqueued);
        assert_eq!(owner.front().unwrap().1.message_id, 32);
        let (next, next_number) = claim(&mut owner);
        assert_eq!(next.1.message_id, 32);
        assert!(owner.claimed(32, &next) && next_number != number);
        assert!(owner.snapshot.retry.wait.is_none());
        assert!(owner.snapshot.retry.host_retries.is_none());
        assert!(
            owner
                .enter_retry_wait_claimed(
                    (&next, next_number),
                    unstarted("execution-next"),
                    170_000
                )
                .unwrap()
                .is_some()
        );
    });
    assert_eq!(alarms.load(Ordering::Relaxed), 1);
}

#[test]
fn a_pending_unproven_front_gets_one_follow_up_after_a_same_execution_max_delay() {
    let _root = TestRuntimeRootGuard::new();
    let unproven = |nonce: &str| RetryCause::PendingUnproven {
        nonce: nonce.into(),
    };
    for (cause, consume_max, next, follow_up) in [
        (unproven("same"), true, unproven("same"), true),
        (unproven("same"), false, unproven("same"), false),
        (unproven("same"), true, unproven("replacement"), false),
        (unstarted("same"), true, unproven("same"), false),
    ] {
        let dir = queue_dir();
        let mut owner = adopt(&dir);
        admit(&mut owner, 41);
        admit(&mut owner, 42);
        let mut now = 0;
        for delay in [30_000, 60_000, 120_000, 240_000, 300_000] {
            let seq = refuse(&mut owner, cause.clone(), now);
            if delay == 300_000 && !consume_max {
                assert!(owner.release_retry_wait(41, seq).unwrap());
            } else {
                now += delay;
                assert_eq!(wait(&owner).due_at_ms, now);
                owner.tick(now).unwrap();
            }
        }
        let (front, number) = claim(&mut owner);
        let entered = owner
            .enter_retry_wait_claimed((&front, number), next.clone(), now)
            .unwrap();
        assert_eq!(entered.is_some(), follow_up);
        if follow_up {
            assert_eq!(wait(&owner).due_at_ms, now + 300_000);
            now += 300_000;
            owner.tick(now).unwrap();
            let (front, number) = claim(&mut owner);
            assert!(owner.pending_unproven_notice_due((&front, number)));
            assert_eq!(
                owner.enter_retry_wait_claimed((&front, number), next, now),
                Ok(None)
            );
        }
        assert_eq!(
            owner.snapshot.retained_inputs[0].input.original.message_id,
            41
        );
        assert_eq!(owner.front().unwrap().1.message_id, 42);
        assert!(owner.snapshot.retry.host_retries.is_none());
    }
}

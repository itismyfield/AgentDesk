use super::retry_wait::{RetryCause, RetryWait};
use super::retry_wait_test_support::assert_original_and_ticket_kept;
use super::source_admission::{Custody, TurnBind};
use super::*;
use serde_json::json;

fn item(id: u64) -> PendingQueueItem {
    use crate::services::turn_orchestrator::test_support::queue_item;
    queue_item(7788002, id, 7, 1, format!("original {id}"))
}

fn queue_dir() -> tempfile::TempDir {
    let root = crate::services::runtime_store::discord_pending_queue_root().unwrap();
    std::fs::create_dir_all(&root).unwrap();
    tempfile::tempdir_in(root).unwrap()
}

fn adopt(dir: &tempfile::TempDir) -> Owner {
    Owner::adopt(dir.path().join("q.json"), "retry-wait".into()).unwrap()
}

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
    owner.snapshot.retry_wait().cloned().expect("a retry wait")
}

fn launchable(owner: &mut Owner) -> bool {
    let front = owner.front();
    front.is_some_and(|front| owner.grant_front(&front).unwrap())
}

fn fail_setup(owner: &mut Owner, now: u64) {
    let (front, number) = claim(owner);
    owner
        .retry_setup_claimed((&front, number), now, None)
        .unwrap();
}

fn deliver(owner: &mut Owner) -> Vec<u64> {
    let (front, number) = claim(owner);
    let followers = owner.followers();
    owner
        .hand_off_claimed((&front, number), followers.len())
        .unwrap();
    std::iter::once(&front.1)
        .chain(&followers)
        .map(|item| item.message_id)
        .collect()
}

fn hold_after_failed_launches(owner: &mut Owner, id: u64) -> (usize, usize) {
    admit(owner, id);
    let (mut launches, mut told) = (0, 0);
    for now in (0..300_000).step_by(1_000) {
        owner.tick(now).unwrap();
        if launchable(owner) {
            launches += 1;
            fail_setup(owner, now);
        }
        if let Some(notice) = owner.owed_setup_notice().unwrap() {
            assert_eq!(notice["input"]["identity"]["primary"], id);
            owner.setup_notice_sent(id).unwrap();
            told += 1;
        }
    }
    (launches, told)
}

#[test]
fn an_unchanged_broken_launch_is_tried_a_few_times_told_once_and_resumed_only_by_a_change() {
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    let (launches, told) = hold_after_failed_launches(&mut owner, 10);
    assert!((2..=5).contains(&launches), "launched {launches} times");
    assert_eq!(told, 1);
    assert!(!launchable(&mut owner));

    drop(owner);
    let mut owner = adopt(&dir);
    assert!(launchable(&mut owner));
    fail_setup(&mut owner, 300_000);
    assert!(!launchable(&mut owner));

    assert!(owner.resume_waiting().unwrap());
    assert!(launchable(&mut owner));
    fail_setup(&mut owner, 300_000);
    assert!(!launchable(&mut owner));

    admit(&mut owner, 11);
    let mut delivered = Vec::new();
    while launchable(&mut owner) {
        delivered.extend(deliver(&mut owner));
    }
    assert_eq!(delivered, [10, 11]);
}

#[test]
fn a_login_needed_after_a_failed_launch_is_still_told() {
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    admit(&mut owner, 10);
    fail_setup(&mut owner, 0);
    admit(&mut owner, 11);
    assert!(launchable(&mut owner));
    assert_eq!(owner.wait_for_login(10, 0).unwrap(), Some(false));
}

#[test]
fn a_refused_setting_outlasts_new_input_and_restart_until_the_setting_changes() {
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    admit(&mut owner, 10);
    claim(&mut owner);
    assert_eq!(owner.wait_for_login(10, u64::MAX).unwrap(), Some(false));
    admit(&mut owner, 11);
    assert!(owner.front().is_none());
    drop(owner);
    let mut owner = adopt(&dir);
    assert!(owner.front().is_none());

    assert!(owner.resume_setup_wait().unwrap());
    claim(&mut owner);
    assert_eq!(owner.wait_for_login(10, u64::MAX).unwrap(), Some(true));
    assert!(owner.front().is_none());

    assert!(owner.resume_waiting().unwrap());
    assert!(!owner.resume_waiting().unwrap());
    let (front, number) = claim(&mut owner);
    assert_eq!(front.1.message_id, 10);
    owner.hand_off_claimed((&front, number), 0).unwrap();
    assert_eq!(claim(&mut owner).0.1.message_id, 11);
}

#[test]
fn a_resend_never_adds_a_second_run_of_its_waiting_original() {
    let press = |owner: &mut Owner, kind: &str, (original, id): (u64, u64)| {
        let token = crate::domain::human_input::resend_token(original);
        let context = json!({"origin":"headless","source":"a2ui_card",
            "metadata":{"human_input":{"origin_id":format!("{kind}:{token}:r1:0")}}});
        for _ in 0..2 {
            let ticket = Ticket::new(&format!("resend-{id}")).unwrap();
            owner
                .admit_with_context(&item(id), ticket, context.clone())
                .unwrap();
        }
        let ticket = Ticket::new(&format!("resend-{id}")).unwrap();
        let turn = owner.exact_turn(&ticket, &item(id)).unwrap();
        assert_ne!(turn, TurnBind::Absent);
    };
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    hold_after_failed_launches(&mut owner, 10);
    press(&mut owner, "a2ui-retained", (10, 90));
    assert_eq!(deliver(&mut owner), [90]);
    assert!(owner.snapshot.items.is_empty());

    let dir = queue_dir();
    let mut owner = adopt(&dir);
    hold_after_failed_launches(&mut owner, 10);
    owner.resume_waiting().unwrap();
    let (front, number) = claim(&mut owner);
    press(&mut owner, "a2ui-retained", (10, 91));
    owner.hand_off_claimed((&front, number), 0).unwrap();
    press(&mut owner, "a2ui-retained", (10, 92));
    assert!(owner.snapshot.items.is_empty());

    press(&mut owner, "a2ui", (10, 93));
    assert_eq!(deliver(&mut owner), [93]);

    admit(&mut owner, 20);
    let (front, number) = claim(&mut owner);
    admit(&mut owner, 21);
    press(&mut owner, "a2ui-retained", (21, 94));
    owner.hand_off_claimed((&front, number), 0).unwrap();
    assert_eq!(deliver(&mut owner), [94]);
    assert!(owner.snapshot.items.is_empty());
}

#[test]
fn switch_moves_a_message_waiting_for_the_previous_ai_login() {
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    admit(&mut owner, 10);
    claim(&mut owner);
    assert_eq!(owner.wait_for_login(10, 0).unwrap(), Some(false));
    drop(owner);
    let mut owner = adopt(&dir);
    assert!(owner.front().is_none());
    let (moved, number) = owner
        .claim_transfer()
        .unwrap()
        .expect("previous AI login wait");
    assert_eq!(moved.1.message_id, 10);
    owner.hand_off_claimed((&moved, number), 0).unwrap();
    drop(owner);
    let owner = adopt(&dir);
    assert!(owner.snapshot.items.is_empty());
    assert!(owner.snapshot.login_wait.is_none());
}

#[test]
fn switch_closes_only_the_previous_effort_continuation_before_moving_users() {
    for queued in [false, true] {
        let dir = queue_dir();
        let mut owner = adopt(&dir);
        admit(&mut owner, 10);
        let request = serde_json::from_value(json!({"operation":"switch-effort",
            "native_session":"old","interrupted_episode":"episode","ready":queued}))
        .unwrap();
        let intent = owner.prepare_effort(Some(request), 7788002, 7).unwrap();
        if queued {
            let c = intent.pending().unwrap();
            owner
                .admit_with_context(
                    &c.original,
                    Ticket::new(&c.ticket).unwrap(),
                    intent.context(),
                )
                .unwrap();
        }
        let (front, number) = owner.claim_transfer().unwrap().unwrap();
        assert_eq!(front.1.message_id, 10);
        owner.hand_off_claimed((&front, number), 0).unwrap();
        drop(owner);
        let restored = adopt(&dir);
        assert!(restored.snapshot.effort_restart.as_ref().unwrap().cancelled);
        assert!(!restored.snapshot.holds_input());
    }
}

#[test]
fn switch_can_move_a_held_message_but_cannot_take_an_active_claim() {
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    admit(&mut owner, 10);
    admit(&mut owner, 11);
    refuse(&mut owner, unstarted("waiting"), 0);
    let (original, number) = owner.claim_transfer().unwrap().unwrap();
    assert!(owner.claim_transfer().unwrap().is_none());
    owner.hand_off_claimed((&original, number), 0).unwrap();
    drop(owner);
    let mut restored = adopt(&dir);
    assert_eq!(claim(&mut restored).0.1.message_id, 11);
}

#[test]
fn restored_wait_keeps_attempts_and_consumes_overdue_once() {
    let dir = queue_dir();
    let mut owner = adopt(&dir);
    admit(&mut owner, 10);
    let first = refuse(&mut owner, unstarted("n"), 0);
    for at in [30_000, 30_000, 900_000] {
        owner.tick(at).unwrap();
    }
    assert_eq!(wait(&owner).attempts, 1, "one due, consumed once");
    assert!(
        !owner.release_retry_wait(10, first).unwrap(),
        "already disarmed"
    );
    let second = refuse(&mut owner, unstarted("n"), 1_000_000);
    assert!(second > first);
    assert!(!owner.release_retry_wait(10, first).unwrap());
    assert_eq!((wait(&owner).attempts, wait(&owner).armed), (1, true));
    drop(owner);
    let mut owner = adopt(&dir);
    assert_eq!(wait(&owner).attempts, 1);
    owner.tick(5_000_000).unwrap();
    owner.tick(5_000_001).unwrap();
    assert_eq!((wait(&owner).attempts, wait(&owner).armed), (2, false));
}

#[test]
fn stale_claim_cannot_request_auto_terminate() {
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
            assert!(owner.snapshot.retry_wait().is_none());
            assert_eq!(owner.never_started_close_claimed((&front, number)), None);
            assert!(!owner.end_never_started_wait(&front, &nonce).unwrap());
            drop(owner);
            owner = adopt(&dir);
            assert_eq!(
                owner
                    .snapshot
                    .front_retry()
                    .and_then(|retry| retry.host_retries.as_ref())
                    .map(|budget| u64::from(budget.issued)),
                Some(i + 1)
            );
        }
        let (front, number) = claim(&mut owner);
        assert_eq!(
            owner.enter_retry_wait_claimed((&front, number), unstarted("execution-5"), 160_000),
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
        assert!(owner.snapshot.retry_wait().is_none());
        assert!(owner.snapshot.front_retry().is_none());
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
        assert!(owner.snapshot.front_retry().is_none());
    }
}

use std::sync::{
    Arc, Barrier,
    atomic::{AtomicU64, Ordering},
};

use poise::serenity_prelude::ChannelId;

use super::super::LeaseSnapshot;
use super::*;

fn key(channel: u64, generation: u64, message: u64) -> DeliveryLeaseKey {
    DeliveryLeaseKey::new(ChannelId::new(channel), generation, message, None, None)
}

fn owned_key(channel: u64, started_at: &str) -> DeliveryLeaseKey {
    DeliveryLeaseKey::new(ChannelId::new(channel), 7, 0, Some(started_at), Some(41))
}

fn coordinate(value: u64) -> ConsumedCoordinate {
    ConsumedCoordinate::new(value).expect("positive test coordinate")
}

fn cell(channel: u64) -> Arc<DeliveryLeaseCell> {
    Arc::new(DeliveryLeaseCell::with_clock_for_test(
        ChannelId::new(channel),
        Arc::new(AtomicU64::new(0)),
    ))
}

fn snapshot(cell: &DeliveryLeaseCell) -> String {
    format!("{:?}", cell.read())
}

fn assert_unleased(cell: &DeliveryLeaseCell) {
    assert!(matches!(cell.read(), LeaseSnapshot::Unleased));
}

#[test]
fn channel_authority_is_coupled_before_acquire_mutation() {
    assert!(ConsumedCoordinate::new(0).is_none());
    let cell_a = cell(51_910);
    let key_b = key(51_911, 1, 2);
    assert!(
        PinnedLeaseCell::acquire(Arc::clone(&cell_a), key_b.clone(), coordinate(1), 10).is_none()
    );
    assert_unleased(&cell_a);

    let cell_b = cell(51_911);
    let canonical = PinnedLeaseCell::acquire(cell_b, key_b, coordinate(1), 10)
        .expect("canonical channel cell acquires");
    assert!(canonical.matches());
}

#[test]
fn transitions_are_single_lock_raii_and_keep_owned_identity() {
    let cell = cell(51_920);
    let started_at = String::from("owned-start");
    let lease_key = owned_key(51_920, &started_at);
    let acquired =
        PinnedLeaseCell::acquire(Arc::clone(&cell), lease_key.clone(), coordinate(41), 100)
            .expect("acquire");
    drop(started_at);
    assert_eq!(Arc::strong_count(&cell), 2);

    let before = super::super::payload_lock_entries_for_test();
    assert!(acquired.renew(200));
    assert_eq!(super::super::payload_lock_entries_for_test() - before, 1);
    let before = super::super::payload_lock_entries_for_test();
    let committed = acquired
        .commit(LeaseOutcome::Delivered)
        .unwrap_or_else(|_| panic!("commit"));
    assert_eq!(super::super::payload_lock_entries_for_test() - before, 1);
    assert_eq!(Arc::strong_count(&cell), 2, "acquired predecessor leaked");
    assert_eq!(committed.key_for_tests(), &lease_key);
    assert!(matches!(
        cell.read(),
        LeaseSnapshot::Committed {
            holder: LeaseHolder::Sink,
            outcome: LeaseOutcome::Delivered,
            start: 41,
            end: 41,
            ..
        }
    ));
    let before = super::super::payload_lock_entries_for_test();
    let released = committed.release().unwrap_or_else(|_| panic!("release"));
    assert_eq!(super::super::payload_lock_entries_for_test() - before, 1);
    assert_eq!(Arc::strong_count(&cell), 2, "committed predecessor leaked");
    drop(released);
    assert_eq!(Arc::strong_count(&cell), 1);
    assert_unleased(&cell);

    let transport_error =
        PinnedLeaseCell::acquire(Arc::clone(&cell), lease_key.clone(), coordinate(41), 300)
            .expect("transport attempt");
    drop(transport_error);
    assert_unleased(&cell);

    let acquired = PinnedLeaseCell::acquire(Arc::clone(&cell), lease_key, coordinate(41), 400)
        .expect("uncommitted attempt");
    let before = super::super::payload_lock_entries_for_test();
    let released = acquired
        .release()
        .unwrap_or_else(|_| panic!("release acquired"));
    assert_eq!(super::super::payload_lock_entries_for_test() - before, 1);
    assert_eq!(Arc::strong_count(&cell), 2);
    drop(released);
    assert_eq!(Arc::strong_count(&cell), 1);
    assert_unleased(&cell);
}

#[test]
fn exact_and_legacy_acquire_have_one_concurrent_winner() {
    enum Result {
        Exact(PinnedLeaseCell<Acquired>),
        Legacy(LeaseToken),
        Lost,
    }

    let cell = cell(51_930);
    let lease_key = key(51_930, 2, 3);
    let barrier = Arc::new(Barrier::new(9));
    let mut threads = Vec::new();
    for index in 0..8 {
        let cell = Arc::clone(&cell);
        let lease_key = lease_key.clone();
        let barrier = Arc::clone(&barrier);
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            if index % 2 == 0 {
                PinnedLeaseCell::acquire(cell, lease_key, coordinate(50), 100)
                    .map_or(Result::Lost, Result::Exact)
            } else {
                cell.acquire(lease_key, LeaseHolder::Sink, 50, 50, 100)
                    .map_or(Result::Lost, Result::Legacy)
            }
        }));
    }
    barrier.wait();
    let results: Vec<_> = threads
        .into_iter()
        .map(|thread| thread.join().expect("acquirer"))
        .collect();
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Result::Exact(_) | Result::Legacy(_)))
            .count(),
        1
    );
    for result in &results {
        match result {
            Result::Exact(guard) => assert!(guard.matches()),
            Result::Legacy(epoch) => assert!(cell.release(*epoch)),
            Result::Lost => {}
        }
    }
    drop(results);
    assert_unleased(&cell);
}

fn assert_identity_mismatches(
    mut transition: impl FnMut(
        &DeliveryLeaseCell,
        &Arc<DeliveryLeaseCell>,
        &DeliveryLeaseKey,
        LeaseToken,
        ConsumedCoordinate,
    ) -> bool,
) {
    let owner = cell(51_940);
    let other = cell(51_940);
    let lease_key = owned_key(51_940, "identity-a");
    let wrong_key = owned_key(51_940, "identity-b");
    let acquired =
        PinnedLeaseCell::acquire(Arc::clone(&owner), lease_key.clone(), coordinate(60), 100)
            .expect("acquire");
    let before = snapshot(&owner);
    for (pinned, candidate_key, token, c) in [
        (
            &other,
            &lease_key,
            acquired.token_for_tests(),
            coordinate(60),
        ),
        (
            &owner,
            &wrong_key,
            acquired.token_for_tests(),
            coordinate(60),
        ),
        (&owner, &lease_key, LeaseToken::next(), coordinate(60)),
        (
            &owner,
            &lease_key,
            acquired.token_for_tests(),
            coordinate(61),
        ),
    ] {
        assert!(!transition(&owner, pinned, candidate_key, token, c));
        assert_eq!(snapshot(&owner), before);
    }
}

#[test]
fn renew_requires_every_exact_identity_field() {
    assert_identity_mismatches(|owner, pinned, key, token, c| {
        owner.renew_exact(pinned, key, token, c, 999)
    });
}

#[test]
fn commit_requires_every_exact_identity_field() {
    assert_identity_mismatches(|owner, pinned, key, token, c| {
        owner.commit_exact(pinned, key, token, c, LeaseOutcome::Delivered)
    });
}

#[test]
fn release_requires_every_exact_identity_field() {
    assert_identity_mismatches(|owner, pinned, key, token, c| {
        owner.release_exact_for_tests(pinned, key, token, c)
    });
}

#[test]
fn reclaim_requires_every_exact_identity_field_and_deadline() {
    assert_identity_mismatches(|owner, pinned, key, token, c| {
        owner.reclaim_exact_if_expired(pinned, key, token, c, 100)
    });
    let owner = cell(51_941);
    let acquired =
        PinnedLeaseCell::acquire(Arc::clone(&owner), key(51_941, 4, 5), coordinate(60), 100)
            .expect("acquire");
    let before = snapshot(&owner);
    assert!(!acquired.reclaim_if_expired(99));
    assert_eq!(snapshot(&owner), before);
    assert!(acquired.reclaim_if_expired(100));
    assert_unleased(&owner);
}

#[test]
fn legacy_surface_cannot_mutate_exact_state_or_replacement() {
    let cell = cell(51_950);
    let lease_key = key(51_950, 7, 8);
    let acquired =
        PinnedLeaseCell::acquire(Arc::clone(&cell), lease_key.clone(), coordinate(70), 10)
            .expect("acquire");
    let before = snapshot(&cell);
    let unrelated = LeaseToken::next();
    assert!(!cell.try_acquire(lease_key.clone(), LeaseHolder::Sink, 70, 70, 20));
    assert!(!cell.renew(unrelated, 20));
    assert!(!cell.commit(unrelated, LeaseOutcome::Delivered));
    assert!(!cell.release(unrelated));
    assert_eq!(snapshot(&cell), before);

    let stale_token = acquired.token_for_tests();
    assert!(acquired.reclaim_if_expired(10));
    let replacement =
        PinnedLeaseCell::acquire(Arc::clone(&cell), lease_key.clone(), coordinate(70), 100)
            .expect("replacement");
    assert_ne!(
        stale_token,
        replacement.token_for_tests(),
        "tokens must never be reused"
    );
    let stale = match acquired.commit(LeaseOutcome::Delivered) {
        Err(stale) => stale,
        Ok(_) => panic!("reclaimed predecessor committed replacement"),
    };
    drop(stale);
    assert!(
        replacement.matches(),
        "stale acquired drop released replacement"
    );

    let replacement_before = snapshot(&cell);
    assert!(!cell.try_acquire(lease_key.clone(), LeaseHolder::Sink, 70, 70, 999));
    assert!(!cell.renew(unrelated, 999));
    assert!(!cell.commit(unrelated, LeaseOutcome::Delivered));
    assert!(!cell.release(unrelated));
    assert_eq!(snapshot(&cell), replacement_before);
    drop(replacement);

    let acquired =
        PinnedLeaseCell::acquire(Arc::clone(&cell), lease_key.clone(), coordinate(70), 200)
            .expect("committed stale acquire");
    let committed = acquired
        .commit(LeaseOutcome::Delivered)
        .unwrap_or_else(|_| panic!("commit"));
    let committed_before = snapshot(&cell);
    assert!(!cell.try_acquire(lease_key.clone(), LeaseHolder::Sink, 70, 70, 999));
    assert!(!cell.renew(unrelated, 999));
    assert!(!cell.commit(unrelated, LeaseOutcome::Unknown));
    assert!(!cell.release(unrelated));
    assert!(!cell.reclaim_if_expired(u64::MAX));
    assert_eq!(snapshot(&cell), committed_before);

    assert!(committed.release_owned_state());
    let successor =
        PinnedLeaseCell::acquire(cell, lease_key, coordinate(70), 300).expect("successor");
    drop(committed);
    assert!(
        successor.matches(),
        "stale committed drop released successor"
    );
}

#[test]
fn ordered_stale_legacy_heartbeat_cannot_renew_replacement() {
    let cell = cell(51_960);
    let lease_key = key(51_960, 9, 10);
    let stale = PinnedLeaseCell::acquire(Arc::clone(&cell), lease_key.clone(), coordinate(80), 10)
        .expect("stale");
    let barrier = Arc::new(Barrier::new(2));
    let thread_cell = Arc::clone(&cell);
    let thread_epoch = stale.token_for_tests();
    let thread_barrier = Arc::clone(&barrier);
    let heartbeat = std::thread::spawn(move || {
        thread_barrier.wait();
        thread_cell.renew(thread_epoch, 9_999)
    });
    assert!(stale.reclaim_if_expired(10));
    let replacement =
        PinnedLeaseCell::acquire(cell, lease_key, coordinate(80), 500).expect("replacement");
    barrier.wait();
    assert!(!heartbeat.join().expect("heartbeat"));
    assert!(replacement.matches());
}

#[test]
fn id0_turns_with_distinct_start_offsets_have_distinct_lease_identities() {
    let ch = ChannelId::new(42);
    let holder = LeaseHolder::Sink;
    let started = Some("2026-07-03 06:00:00");
    let turn_a = DeliveryLeaseKey::new(ch, 0, 0, started, Some(0));
    let turn_b = DeliveryLeaseKey::new(ch, 0, 0, started, Some(128));
    assert_ne!(turn_a, turn_b);

    let c = cell(ch.get());
    let first = c.acquire(turn_a, holder, 0, 64, 10).expect("first lease");
    assert!(c.reclaim_if_expired(10));
    let second = c
        .acquire(turn_b.clone(), holder, 0, 64, 1_000)
        .expect("successor lease");

    assert!(!c.commit(first, LeaseOutcome::Delivered));
    assert!(!c.release(first));
    assert!(matches!(
        c.read(),
        LeaseSnapshot::Leased { key, .. } if key == turn_b
    ));
    assert!(c.commit(second, LeaseOutcome::Delivered));
    assert!(c.release(second));
}

#[test]
fn same_key_range_stale_bridge_attempt_cannot_touch_successor() {
    let now = Arc::new(AtomicU64::new(0));
    let c = DeliveryLeaseCell::with_clock_for_test(ChannelId::new(7), Arc::clone(&now));
    let t = key(7, 0, 400);
    let take = |deadline| c.acquire(t.clone(), LeaseHolder::Bridge, 0, 12, deadline);
    let stale = take(10).expect("first lease");
    now.store(9, Ordering::Release);
    assert!(c.renew(stale, 20));
    now.store(10, Ordering::Release);
    assert!(
        take(100).is_none(),
        "a fresh heartbeat blocks the competitor"
    );
    now.store(20, Ordering::Release);
    assert!(matches!(c.read(), LeaseSnapshot::Unleased));
    assert!(
        !c.renew(stale, 200),
        "an expired epoch cannot resurrect itself"
    );
    let successor = take(100).expect("acquire reclaims the expired lease without a sweep");
    assert!(successor.issued_after_for_test(stale));
    assert!(!c.renew(stale, 2_000));
    assert!(!c.commit(stale, LeaseOutcome::Delivered));
    assert_eq!(
        c.commit_after(stale, &mut || panic!("stale epoch must not advance")),
        None
    );
    assert!(!c.release(stale));
    assert!(matches!(
        c.read(),
        LeaseSnapshot::Leased { holder: LeaseHolder::Bridge, key, start: 0, end: 12, .. } if key == t
    ));
    assert!(c.renew(successor, 2_000));
    assert!(c.commit(successor, LeaseOutcome::Delivered));
    assert!(c.release(successor));
    assert_unleased(&c);
}

#[test]
fn settlement_remains_exclusive_during_synchronous_side_effect() {
    let ch = ChannelId::new(51_960);
    let clock = Arc::new(AtomicU64::new(0));
    let cell = DeliveryLeaseCell::with_clock_for_test(ch, clock.clone());
    let lease_key = key(ch.get(), 1, 2);
    let first = cell
        .acquire(lease_key.clone(), LeaseHolder::Sink, 1, 2, 10)
        .unwrap();
    let outcome = cell.commit_after(first, &mut || {
        clock.store(10, Ordering::Relaxed);
        assert!(!cell.release(first));
        assert!(
            cell.acquire(lease_key.clone(), LeaseHolder::Bridge, 1, 2, 20)
                .is_none()
        );
        LeaseOutcome::Delivered
    });
    assert_eq!(outcome, Some(LeaseOutcome::Delivered));
    assert!(cell.release(first));
    let second = cell
        .acquire(lease_key, LeaseHolder::Bridge, 1, 2, 20)
        .unwrap();
    assert!(second.issued_after_for_test(first));
    assert!(
        cell.commit_after(first, &mut || panic!("stale epoch wrote"))
            .is_none()
    );
    assert!(cell.release(second));
}

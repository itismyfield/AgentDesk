use super::{increment_counter, saturating_decrement_counter};
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn saturating_decrement_counter_does_not_underflow_zero() {
    let counter = AtomicUsize::new(0);

    assert!(!saturating_decrement_counter(&counter));
    assert_eq!(counter.load(Ordering::Relaxed), 0);
}

#[test]
fn saturating_decrement_counter_decrements_positive_value() {
    let counter = AtomicUsize::new(2);

    assert!(saturating_decrement_counter(&counter));
    assert_eq!(counter.load(Ordering::Relaxed), 1);
}

#[test]
fn increment_counter_increments_once_and_returns_new_value() {
    let counter = AtomicUsize::new(0);

    assert_eq!(increment_counter(&counter, "unit_test"), 1);
    assert_eq!(counter.load(Ordering::Relaxed), 1);
}

#[test]
fn paired_increment_then_decrement_keeps_counter_balanced() {
    let counter = AtomicUsize::new(0);

    // A single activated mailbox transition: +1 on start, -1 on finish.
    increment_counter(&counter, "mailbox_started");
    assert_eq!(counter.load(Ordering::Relaxed), 1);
    assert!(saturating_decrement_counter(&counter));
    assert_eq!(counter.load(Ordering::Relaxed), 0);
}

#[test]
fn increment_counter_is_strictly_additive_across_repeated_calls() {
    let counter = AtomicUsize::new(0);

    for expected in 1..=6 {
        assert_eq!(increment_counter(&counter, "repeated_site"), expected);
    }
    assert_eq!(counter.load(Ordering::Relaxed), 6);
}

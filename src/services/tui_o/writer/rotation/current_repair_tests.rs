use super::*;

#[test]
fn checkpoint_ahead_of_a_valid_log_prefix_requires_unknown() {
    let a = source("a", 1);
    let logged = named(vec![bind(1, "pane", None, BindingTarget::Source(a))]);
    assert!(
        matches!(Current::of(Some(&logged), Some(2)), Current::Unknown),
        "a complete JSON prefix does not cover the already-durable checkpoint"
    );
}

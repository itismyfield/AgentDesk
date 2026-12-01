//! The child re-runs whose O funnel tests compile in this crate; the rest are in `child_funnel_tests.rs`.

use super::test_override::funnel_as_child;

fn run(prefix: &str, rest: &str) {
    funnel_as_child(&format!("{prefix}{rest}"));
}

#[test]
fn child_w20_idle_range_is_consumed_without_transport() {
    run(
        "services::discord::session_relay_sink::",
        "delivery_orchestration_tests::o_delegated_idle_range_is_consumed_once_without_transport_or_evidence",
    );
}

#[test]
fn child_w21_task_response_leaves_no_legacy_claim() {
    run(
        "services::discord::session_relay_sink::",
        "task_notification_context::tests::o_delegated_task_response_leaves_no_legacy_claim",
    );
}

#[test]
fn child_w33_stale_leak_recovery_resends_nothing() {
    run(
        "services::discord::health::recovery::",
        "o_stale_leak_cut_tests::o_delegated_stale_leak_recovery_resends_nothing",
    );
}

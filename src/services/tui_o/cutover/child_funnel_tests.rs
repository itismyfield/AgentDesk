//! Each census funnel's O test re-run with its channel as a recorded thread child of a selected
//! parent. W10 builds its own boot and keeps its child case beside it.

use super::test_override::funnel_as_child;

const EPILOGUE: &str =
    "services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_tests::";

fn run(prefix: &str, rest: &str) {
    funnel_as_child(&format!("{prefix}{rest}"));
}

#[test]
fn child_w11_cancelled_partial_body_is_not_replaced() {
    run(
        "services::discord::turn_bridge::terminal_outcome_delivery::",
        "delivery_epilogue_tests::o_delegated_cancelled_partial_body_is_not_replaced",
    );
}

#[test]
fn child_w13_foreign_custody_follows_destination_membership() {
    run(
        EPILOGUE,
        "rowless_receipt_tests::o_delegated_foreign_custody_follows_destination_membership",
    );
}

#[test]
fn child_w30_recovery_body_posts_only_the_marker() {
    run(
        "services::discord::recovery_engine::",
        "o_recovery_cut_tests::o_delegated_recovery_body_posts_only_the_marker_without_evidence",
    );
}

#[test]
fn child_w31_captured_recovery_range_is_consumed_without_send() {
    run(
        "services::discord::recovery_engine::",
        "o_recovery_cut_tests::o_delegated_captured_recovery_range_is_consumed_without_send",
    );
}

#[test]
fn child_w34_restart_handoff_keeps_only_the_marker() {
    run(
        "services::discord::tmux_restart_handoff::",
        "o_cut_tests::o_delegated_restart_handoff_keeps_only_the_marker",
    );
}

#[test]
fn child_w35_anchor_repost_is_skipped() {
    run(
        "services::discord::recovery_paths::",
        "o_anchor_repost_tests::o_delegated_anchor_repost_is_skipped",
    );
}

#[test]
fn child_backstop_done_turn_needs_no_legacy_confirmation() {
    run(
        "services::discord::turn_finalizer::",
        "watcher_backstop::tests::o_delegated_done_turn_needs_no_legacy_delivery_confirmation",
    );
}

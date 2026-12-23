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

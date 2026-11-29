//! Empty-response recovery module boundary.

mod guidance;
pub(super) use guidance::empty_response_guidance;
mod handler;
#[cfg(any(test, feature = "test-support"))]
#[path = "empty_response_recovery/output_growth_test_support.rs"]
pub(crate) mod output_growth;

pub(super) use handler::{
    EmptyResponseRecoveryContext, EmptyResponseRecoveryMessage, EmptyResponseRecoveryOutcome,
    EmptyResponseRecoveryState, handle_empty_response_recovery,
};

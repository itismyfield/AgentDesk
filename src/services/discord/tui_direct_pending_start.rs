mod state;
#[cfg(unix)]
pub(in crate::services::discord) use state::no_pending_channel_start;
#[cfg(any(test, feature = "test-support"))]
pub use state::{
    PENDING_START_MAX_CLAIM_ATTEMPTS, PendingStartState, delete, mark_absent,
    pending_synthetic_start_abandoned, persist, records_for_channel, reset_present_for_tests, root,
};
pub use state::{
    TuiDirectPendingStart, discard_legacy_waiting, load_all,
    pending_synthetic_start_blocks_idle_kickoff, pending_synthetic_start_present, turn_retirement,
};

#[cfg(test)]
mod tests;

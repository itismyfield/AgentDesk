//! The bridge tests' handle on intake's own conversion of a provider `Err` into the turn's frame.

use crate::services::agent_protocol::StreamMessage;

/// The frame intake sends the bridge for an executor `Err` outside a managed submission.
macro_rules! __upper_host_vis_6 {
    ($v6_0:vis) => {
$v6_0 fn producer_error_frame(
    channel_id: u64,
    error: String,
) -> Option<StreamMessage> {
    super::producer_error(None, channel_id, error)
}
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_6!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_6!(pub(in crate::services::discord));

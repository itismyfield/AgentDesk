pub(in crate::services::discord) use super::footer_activity_test_support::{
    START, assert_terminal_subagent_count, rollover_splits,
};
use super::*;
use crate::config::ToolActivityDisplay;
use crate::services::discord::SharedData;
use std::sync::Arc;

pub(in crate::services::discord) fn six_tool_fixture(
    mode: ToolActivityDisplay,
    channel: ChannelId,
) -> Arc<SharedData> {
    footer_activity_test_support::six_tool_shared(
        mode,
        channel,
        crate::services::discord::make_shared_data_for_tests(),
    )
}

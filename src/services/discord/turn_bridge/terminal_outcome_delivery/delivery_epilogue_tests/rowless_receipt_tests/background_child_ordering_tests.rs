//! Real tool registration, transcript collection, and terminal HTTP write races.

use crate::services::agent_protocol::{RuntimeHandoffKind, StreamMessage};
use crate::services::discord::inflight;
use crate::services::discord::turn_bridge::terminal_outcome_delivery::delivery_epilogue_test_support::{
    DRIVER_CHANNEL_ID, DRIVER_CURRENT_MSG_ID, DRIVER_USER_MSG_ID,
    TerminalDeliveryDriver, prove_claude_input,
};
use crate::services::discord::turn_bridge::{
    BridgeCompletionSignal, TurnBridgeContext, spawn_turn_bridge,
};
use crate::services::dispatched_sessions::{HookSessionBody, HookSessionQuery};
use crate::services::memory::TokenUsage;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::tui_prompt_dedupe::{self, TuiRuntimeBinding};
use poise::serenity_prelude::{ChannelId, MessageId, UserId};
use std::io::Write as _;
use std::sync::Arc;

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn unreadable_retained_custody_keeps_restored_head_pg() {
    crate::services::discord::commands::control::codex_clear_relaunch_tests::absent_launch_tests::custody_tests::unreadable_retained_custody_case(
        concat!(module_path!(), "::unreadable_retained_custody_keeps_restored_head_pg"),
    ).await;
}

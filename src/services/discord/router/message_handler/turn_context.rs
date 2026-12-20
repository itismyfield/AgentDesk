//! Shared ordering for user context; attachment lifetime remains with the provider invocation.
use super::*;
use crate::services::discord::prompt_builder::ChannelRecentContextManifestInput;

pub(in crate::services::discord) struct TurnContext<'a> {
    pub provider: &'a ProviderKind,
    pub session_id: Option<&'a str>,
    pub uploads: &'a [String],
    pub trigger: Option<String>,
    pub reply: Option<&'a str>,
    pub recent: Option<&'a ChannelRecentContextManifestInput>,
    pub knowledge: Option<&'a str>,
    pub author_name: &'a str,
    pub author_id: UserId,
    pub user_input: String,
}

impl TurnContext<'_> {
    pub(super) fn build(self) -> String {
        super::input_payload::render_turn(self)
    }
}

pub(super) fn panel_strategy(
    session: Option<String>,
    reason: &'static str,
    recent: Option<&ChannelRecentContextManifestInput>,
    retry: Option<&super::super::turn_start::FormattedSessionRetryContext>,
) -> (Option<String>, &'static str, Option<usize>) {
    (session, reason, panel_history_count(recent, retry))
}

pub(super) fn panel_history_count(
    recent: Option<&ChannelRecentContextManifestInput>,
    retry: Option<&super::super::turn_start::FormattedSessionRetryContext>,
) -> Option<usize> {
    recent
        .map(|context| context.pair_count)
        .filter(|&count| count > 0)
        .or_else(|| retry.map(|context| context.recovery_message_count()))
        .filter(|&count| count > 0)
}

pub(in crate::services::discord::router) use super::input_payload::render_input_chunks;

pub(in crate::services::discord) fn retired_dm_target(value: &serde_json::Value) -> bool {
    (!value["is_dm"].is_null() && value["is_dm"] != false)
        || !value["dm_user_id"].is_null()
        || !value["dmUserId"].is_null()
        || value["delivery_bot"] == "dm"
}

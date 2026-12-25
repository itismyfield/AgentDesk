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

pub(super) async fn fill_thread(
    turn: &mut ExecutionContext,
    http: &Arc<serenity::Http>,
    cache: Option<&Arc<serenity::cache::Cache>>,
    parent: Option<&(ChannelId, Option<String>)>,
) {
    let Some((parent, _)) = parent else {
        return;
    };
    let title = resolve_channel_category(http, cache, ChannelId::new(turn.channel_id));
    let (title, _) = session_runtime::scope_intake_reads(false, title).await;
    turn.logical_channel_id = Some(parent.get());
    turn.thread_id = Some(turn.channel_id);
    turn.thread_title = title;
}

pub(super) fn panel_strategy(
    session: Option<String>,
    reason: &'static str,
    recent: Option<&ChannelRecentContextManifestInput>,
) -> (Option<String>, &'static str, Option<usize>) {
    let pairs = recent.map(|context| context.pair_count);
    (session, reason, pairs.filter(|&count| count > 0))
}

pub(in crate::services::discord::router) use super::input_payload::render_input_chunks;

pub(in crate::services::discord) fn retired_dm_target(value: &serde_json::Value) -> bool {
    (!value["is_dm"].is_null() && value["is_dm"] != false)
        || !value["dm_user_id"].is_null()
        || !value["dmUserId"].is_null()
        || value["delivery_bot"] == "dm"
}

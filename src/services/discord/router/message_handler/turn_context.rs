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

pub(super) fn panel_history_count(
    recent: Option<&ChannelRecentContextManifestInput>,
    retry: Option<&super::super::turn_start::FormattedSessionRetryContext>,
) -> Option<usize> {
    recent
        .map(|context| context.pair_count)
        .filter(|&count| count > 0)
        .or_else(|| {
            retry
                .map(|context| context.recovery_message_count())
                .filter(|&count| count > 0)
        })
}

pub(in crate::services::discord::router) use super::input_payload::render_input_chunks;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_panel_counts_only_rendered_recent_pairs() {
        use crate::services::discord::placeholder_live_events::PlaceholderLiveEvents;
        use crate::services::observability::turn_lifecycle::SessionStrategyDetails;

        let recent = ChannelRecentContextManifestInput {
            rendered_context: "test context".into(),
            pair_count: 2,
            audit_reason: "cleared;pairs=2;previous_session=true".into(),
            pair_context_offset: 0,
        };
        let displayed = panel_history_count(Some(&recent), None).unwrap();
        let details =
            SessionStrategyDetails::fresh_with_recovery("session_cleared_by_user", displayed);
        let events = PlaceholderLiveEvents::default();
        let channel = ChannelId::new(1);
        assert!(events.set_session_panel_lifecycle_event(
            channel,
            None,
            "session_fresh",
            &serde_json::to_value(details).unwrap(),
        ));
        let banner = events
            .claim_session_banner_line(channel, &ProviderKind::Claude)
            .unwrap();
        assert!(banner.contains("(최근 대화 2개를 읽어들였습니다)"));
    }
}

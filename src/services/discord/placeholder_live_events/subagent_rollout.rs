use crate::services::agent_protocol::StatusEvent;

/// Feed exact child observations into the existing footer owner; no description fallback.
pub(super) fn refresh_observed_children(
    live: &super::PlaceholderLiveEvents,
    channel: poise::serenity_prelude::ChannelId,
    provider: &crate::services::provider::ProviderKind,
) {
    use crate::services::claude_tui::activity::{self, Background};
    if !matches!(provider, crate::services::provider::ProviderKind::Claude) {
        return;
    }
    let Some(snapshot) = activity::cached_for_channel(channel.get()) else {
        return;
    };
    let Some(entry) = live.status_by_channel.get(&channel) else {
        return;
    };
    let mut state = entry.lock().unwrap_or_else(|e| e.into_inner());
    if !snapshot.current() {
        return;
    }
    // Child observations do not change the parent's status or completion clock.
    let parent_status = state.status.clone();
    let parent_completed_at = state.completed_at;
    for child in snapshot.children {
        let event = match (child.subagent, child.finished) {
            (true, Some(success)) => StatusEvent::SubagentEnd {
                success,
                agent_id: None,
                desc: None,
                tool_use_id: Some(child.tool_id),
                summary: None,
                ack_only: false,
            },
            (true, None) => StatusEvent::SubagentStart {
                subagent_type: None,
                desc: None,
                agent_id: child.agent_id,
                tool_use_id: Some(child.tool_id),
                background: true,
            },
            (false, Some(success)) => StatusEvent::BackgroundTaskEnd {
                tool_use_id: child.tool_id,
                success,
            },
            (false, None) => StatusEvent::BackgroundTaskStart {
                name: child.tool_name,
                summary: "Background task".into(),
                tool_use_id: child.tool_id,
            },
        };
        state.apply(event);
    }
    state.status = parent_status;
    state.completed_at = parent_completed_at;
    state.background_agent_pending = snapshot.background != Background::Clear;
}

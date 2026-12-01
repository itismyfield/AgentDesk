use poise::serenity_prelude::ChannelId;

use super::{DiscordSession, validated_path};

pub(crate) fn load_session_runtime_state(
    sessions: &mut std::collections::HashMap<ChannelId, DiscordSession>,
    channel_id: ChannelId,
) -> Option<(Option<String>, bool, String)> {
    sessions.get_mut(&channel_id).and_then(|session| {
        let current_path = validated_path(session, channel_id)?;
        Some((
            session.session_id.clone(),
            session.memento_context_loaded,
            current_path,
        ))
    })
}

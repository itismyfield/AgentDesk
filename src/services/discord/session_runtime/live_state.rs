use poise::serenity_prelude::ChannelId;

use super::{DiscordSession, validated_path};
use crate::services::session_host::adopted;

pub fn load_session_runtime_state(
    sessions: &mut std::collections::HashMap<ChannelId, DiscordSession>,
    channel_id: ChannelId,
) -> Option<(Option<String>, bool, String)> {
    if let Some(held) = adopted::by_channel(channel_id.get())
        && let Some(adoption) = held.external()
    {
        let session = sessions
            .entry(channel_id)
            .or_insert_with(|| DiscordSession::new(channel_id));
        session.current_path = Some(adoption.cwd.clone());
        session.channel_name = Some(adoption.channel_name.clone());
    }
    sessions.get_mut(&channel_id).and_then(|session| {
        let current_path = validated_path(session, channel_id)?;
        Some((
            session.session_id.clone(),
            session.memento_context_loaded,
            current_path,
        ))
    })
}

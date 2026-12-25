use super::super::*;

/// The channel model overrides saved in `bot_settings`, as boot restores them.
pub(in crate::services::discord) fn restored_model_overrides(
    bot_settings: &DiscordBotSettings,
) -> Vec<(ChannelId, String)> {
    bot_settings
        .channel_model_overrides
        .iter()
        .filter_map(|(channel_id, model)| {
            channel_id
                .parse::<u64>()
                .ok()
                .map(|id| (ChannelId::new(id), model.clone()))
        })
        .collect()
}

/// Puts restored model overrides into the map a turn reads its model from.
pub(in crate::services::discord) fn restore_model_overrides(
    into: &dashmap::DashMap<ChannelId, String>,
    restored: &[(ChannelId, String)],
) {
    for (channel_id, model) in restored {
        into.insert(*channel_id, model.clone());
    }
}

pub(super) fn restored_enabled_channels(settings: &HashMap<String, bool>) -> Vec<ChannelId> {
    let mut channels: Vec<ChannelId> = settings
        .iter()
        .filter_map(|(channel_id, enabled)| {
            if !*enabled {
                return None;
            }
            channel_id.parse::<u64>().ok().map(ChannelId::new)
        })
        .collect();
    channels.sort_unstable_by_key(|channel_id| channel_id.get());
    channels
}

pub(super) fn restored_fast_mode_resets(
    settings: &DiscordBotSettings,
) -> (dashmap::DashSet<String>, dashmap::DashSet<ChannelId>) {
    let entries = &settings.channel_fast_mode_reset_pending;
    let channels = entries
        .iter()
        .filter_map(|entry| {
            let id = entry.split_once(':').map_or(entry.as_str(), |(_, id)| id);
            id.parse::<u64>().ok().map(ChannelId::new)
        })
        .collect();
    (entries.iter().cloned().collect(), channels)
}

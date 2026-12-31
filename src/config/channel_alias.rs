pub fn resolve_channel_alias(alias: &str) -> Option<u64> {
    let alias = alias.trim();
    if alias.is_empty() {
        return None;
    }

    super::runtime_config_optional()?
        .agents
        .iter()
        .flat_map(|agent| agent.channels.iter())
        .filter(|(_, channel)| channel.aliases().iter().any(|name| name == alias))
        .find_map(|(_, channel)| channel.channel_id()?.parse().ok())
}

pub fn channel_snowflake(channel: &str) -> Option<u64> {
    let channel = channel.trim();
    resolve_channel_alias(channel)
        .or_else(|| channel.parse().ok())
        .filter(|id| *id != 0)
}

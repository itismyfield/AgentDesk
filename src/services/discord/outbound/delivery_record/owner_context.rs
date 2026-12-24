use super::*;

fn read_watcher_owner_context_at(path: &Path) -> Option<WatcherOwnerContext> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

pub(super) fn watcher_owner_channel_from_context_at(
    path: &Path,
    tmux_session_name: &str,
    current_generation_mtime_ns: i64,
) -> Option<u64> {
    let context = read_watcher_owner_context_at(path)?;
    if context.watcher_owner_channel_id == 0 || context.tmux_session_name != tmux_session_name {
        return None;
    }
    if context.generation_mtime_ns == 0
        || context.generation_mtime_ns != current_generation_mtime_ns
    {
        return None;
    }
    Some(context.watcher_owner_channel_id)
}

pub fn watcher_owner_channel_for_delivery_channel(
    provider: &ProviderKind,
    delivery_channel: ChannelId,
    tmux_session_name: &str,
) -> Option<ChannelId> {
    if tmux_session_name.is_empty() {
        return None;
    }
    let path = delivery_owner_context_path(provider, delivery_channel.get())?;
    watcher_owner_channel_from_context_at(
        &path,
        tmux_session_name,
        current_generation_mtime_ns(tmux_session_name),
    )
    .map(ChannelId::new)
}

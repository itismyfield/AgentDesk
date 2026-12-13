use super::*;

pub(super) fn retires(
    provider: &ProviderKind,
    channel_id: ChannelId,
    pin: Option<&discord::inflight::InflightEpisodePin>,
) -> bool {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    let Some(pin) = pin else {
        return false;
    };
    let Ok(locked) = discord::inflight::lock_inflight_episode(provider, channel_id.get(), pin)
    else {
        return false;
    };
    if !matches!(locked.state().runtime_kind, Some(ClaudeTui | CodexTui)) {
        return false;
    }
    drop(locked);
    tracing::info!(
        channel_id = channel_id.get(),
        provider = provider.as_str(),
        "STALL-WATCHDOG: native TUI episode is relayed by tui_o; retiring its legacy watcher retry"
    );
    clear_watcher_absence(provider, channel_id);
    true
}

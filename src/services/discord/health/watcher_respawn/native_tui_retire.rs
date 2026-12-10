//! #7651 D14: a pinned native TUI episode is relayed by tui_o, never by a respawned legacy watcher.
use super::*;

/// Retires the absence entry when `pin` is still the exact current row and that row explicitly
/// records a Claude or Codex TUI runtime. Returns `true` when the legacy respawn must be skipped.
///
/// Only the explicit `runtime_kind` counts: an unset kind, a changed row or a failed lock falls
/// through to the existing path unchanged, and nothing on the row itself is touched.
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

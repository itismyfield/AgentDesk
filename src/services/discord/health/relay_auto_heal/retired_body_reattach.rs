//! #7651 D22: the probe no longer reattaches a retired TUI body watcher.

use poise::serenity_prelude::ChannelId;

use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::inflight::load_inflight_state;
use crate::services::provider::ProviderKind;

/// Claude/Codex TUI bodies go through tui_o, so a stalled backlog keeps the
/// turn for the sweep. A legacy tmux wrapper still needs its output watcher.
pub(super) fn probe_may_reattach(provider: &ProviderKind, channel_id: ChannelId) -> bool {
    let may_reattach = !load_inflight_state(provider, channel_id.get()).is_some_and(|row| {
        matches!(
            row.runtime_kind_for_recovery(),
            RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui
        )
    });
    #[cfg(test)]
    if may_reattach {
        test_support::record(channel_id);
    }
    may_reattach
}

#[cfg(test)]
pub(super) mod test_support {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    use poise::serenity_prelude::ChannelId;

    static REQUESTS: LazyLock<Mutex<HashMap<u64, u32>>> = LazyLock::new(Default::default);

    pub(super) fn record(channel_id: ChannelId) {
        *REQUESTS
            .lock()
            .unwrap()
            .entry(channel_id.get())
            .or_default() += 1;
    }

    /// Probe `ReattachWatcher` requests admitted for this channel.
    pub fn take(channel_id: ChannelId) -> u32 {
        REQUESTS
            .lock()
            .unwrap()
            .remove(&channel_id.get())
            .unwrap_or(0)
    }
}

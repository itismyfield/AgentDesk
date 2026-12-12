//! The probe no longer reattaches a retired TUI body watcher.

use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::HealthRegistry;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::SharedData;
use crate::services::discord::inflight::load_inflight_state_read_only;
use crate::services::discord::relay_recovery::{
    self, RelayRecoveryActionKind, RelayRecoveryApplySource, RelayRecoveryError,
    RelayRecoveryResponse,
};
use crate::services::provider::ProviderKind;

fn is_tui(kind: Option<RuntimeHandoffKind>) -> bool {
    matches!(
        kind,
        Some(RuntimeHandoffKind::ClaudeTui | RuntimeHandoffKind::CodexTui)
    )
}

/// Rebind resolves the runtime from the tmux marker or binding before the row,
/// so any TUI evidence keeps the turn for the sweep. Legacy wrappers still reattach.
pub(super) fn probe_may_reattach(
    provider: &ProviderKind,
    channel_id: ChannelId,
    snapshot_tmux_session: Option<&str>,
) -> bool {
    let row = load_inflight_state_read_only(provider, channel_id.get());
    if row
        .as_ref()
        .is_some_and(|row| is_tui(Some(row.runtime_kind_for_recovery())))
    {
        return false;
    }
    let row_session = row
        .as_ref()
        .and_then(|row| row.tmux_session_name.as_deref());
    ![row_session, snapshot_tmux_session]
        .into_iter()
        .flatten()
        .filter(|session| !session.trim().is_empty())
        .any(|session| {
            is_tui(crate::services::tmux_common::resolve_tmux_runtime_kind_marker(session))
                || is_tui(
                    crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(session)
                        .map(|binding| binding.runtime_kind),
                )
        })
}

/// The probe's `ReattachWatcher` request boundary.
pub(super) async fn request_probe_reattach(
    registry: &HealthRegistry,
    shared: Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Result<RelayRecoveryResponse, RelayRecoveryError> {
    #[cfg(test)]
    test_support::record(channel_id);
    relay_recovery::auto_apply_relay_recovery_for_shared(
        registry,
        shared,
        provider,
        channel_id.get(),
        RelayRecoveryActionKind::ReattachWatcher,
        RelayRecoveryApplySource::ProbeAutoHeal,
    )
    .await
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

    /// Probe `ReattachWatcher` requests issued for this channel.
    pub fn take(channel_id: ChannelId) -> u32 {
        REQUESTS
            .lock()
            .unwrap()
            .remove(&channel_id.get())
            .unwrap_or(0)
    }
}

//! A channel's exact Bound session found before any watcher claims it: Herdr's
//! admitted execution, else a Codex TUI whose verified ownership proof names its native source.
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::SharedData;
use crate::services::platform::tmux::PaneLiveness;
use crate::services::provider::ProviderKind;
use crate::services::tmux_common::with_tmux_source_authority;
use crate::services::tmux_diagnostics::probe_tmux_session_pane_liveness;
use crate::services::tui_prompt_dedupe as dedupe;
use poise::serenity_prelude::ChannelId;
use std::sync::Arc;

pub(in crate::services::discord::turn_presence::activity) async fn admitted(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Option<String> {
    if let Some(logical) = super::herdr_bound::admitted(shared, provider, channel).await {
        return Some(logical);
    }
    if *provider == ProviderKind::Codex {
        return codex_owner(channel.get()).await;
    }
    None
}

/// Admits a live tmux pane whose current runtime binding matches the channel's verified source.
pub async fn codex_owner(channel: u64) -> Option<String> {
    for (tmux, _) in dedupe::runtime_bindings_for_kind(RuntimeHandoffKind::CodexTui) {
        if dedupe::owner_channel_for_tmux_session(&tmux) != Some(channel)
            || probe_tmux_session_pane_liveness(&tmux).await != PaneLiveness::Live
        {
            continue;
        }
        // Retained bindings can outlive their panes. Recheck ownership after the probe too.
        let exact = with_tmux_source_authority(&tmux, |authority| {
            dedupe::owner_channel_for_tmux_session(&tmux) == Some(channel)
                && dedupe::codex_verified_requires_proof_under_source_authority(authority)
                && dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)
                    .is_some()
        });
        if exact {
            return Some(tmux);
        }
    }
    None
}

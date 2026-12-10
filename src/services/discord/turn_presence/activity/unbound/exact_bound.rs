//! A channel's exact Bound session found before any watcher claims it (#7651 D11): Herdr's
//! admitted execution, else a Codex TUI whose verified ownership proof names its native source.
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::tmux_common::with_tmux_source_authority;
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
    (*provider == ProviderKind::Codex)
        .then(|| codex_owner(channel.get()))
        .flatten()
}

/// The tmux session whose current runtime binding is the exact source its verified Codex
/// ownership proves for `channel`. A legacy or unproven source stays Unbound: no Ready from it.
pub fn codex_owner(channel: u64) -> Option<String> {
    dedupe::runtime_bindings_for_kind(RuntimeHandoffKind::CodexTui)
        .into_iter()
        .map(|(tmux, _)| tmux)
        .filter(|tmux| dedupe::owner_channel_for_tmux_session(tmux) == Some(channel))
        .find(|tmux| {
            with_tmux_source_authority(tmux, |authority| {
                dedupe::codex_verified_requires_proof_under_source_authority(authority)
                    && dedupe::runtime_binding_for_tmux_session_under_source_authority(authority)
                        .is_some()
            })
        })
}

use super::super::*;

pub(super) fn commit_completed_binding(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    panel_message_id: Option<MessageId>,
) {
    if !shared.ui.two_message_panel_enabled {
        return;
    }
    let Some(panel_message_id) = normalize_status_panel_message_id(panel_message_id) else {
        return;
    };
    if let Err(error) =
        crate::services::discord::status_panel_singleton_store::commit_if_owned_or_current(
            provider,
            &shared.token_hash,
            channel_id.get(),
            panel_message_id.get(),
        )
    {
        tracing::warn!(
            provider = %provider.as_str(),
            channel_id = channel_id.get(),
            panel_message_id = panel_message_id.get(),
            error = %error,
            "failed to durably commit completed two-message singleton panel"
        );
    }
}

/// A deleted two-message panel the channel's singleton has since replaced with a newer one
/// (moved below O's posts); its completion already shows there, so no fallback is sent.
pub(super) fn moved_on(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    panel_message_id: MessageId,
) -> bool {
    shared.ui.two_message_panel_enabled
        && crate::services::discord::status_panel_singleton_store::load(
            provider,
            &shared.token_hash,
            channel_id.get(),
        )
        .is_some_and(|binding| binding.panel_message_id > panel_message_id.get())
}

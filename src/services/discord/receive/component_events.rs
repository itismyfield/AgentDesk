use super::*;
use crate::services::chat::model_picker_interaction::handle_model_picker_interaction;
use crate::services::chat::outbound::channel::turn_io;

pub(super) fn is_model_picker_component_custom_id(
    custom_id: &str,
    fallback_channel_id: ChannelId,
) -> bool {
    crate::services::chat::actions::config::parse_model_picker_custom_id(
        custom_id,
        fallback_channel_id,
    )
    .is_some()
}

pub(super) async fn interaction_allowed(
    ctx: &serenity::Context,
    data: &Data,
    channel: ChannelId,
    payload: Option<&serenity::PartialChannel>,
) -> bool {
    let settings = data.shared.settings.read().await.clone();
    if settings::bot_settings_allow_channel(&settings, channel) {
        return true;
    }
    let binding =
        match crate::services::chat::outbound::channel::interaction_binding(channel, payload) {
            None => session_runtime::checked_thread_parent(&turn_io(&ctx.http), channel)
                .await
                .ok()
                .flatten(),
            known => known,
        };
    binding.is_some_and(|binding| settings::bot_settings_allow_channel(&settings, binding))
}

pub(super) async fn handle_component_if_applicable(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if crate::services::chat::button_cards::component(ctx, component, data).await? {
        return Ok(true);
    }
    #[cfg(unix)]
    if crate::services::chat::session_choice::component(ctx, component, data).await? {
        return Ok(true);
    }
    if crate::services::chat::decisions::discussion::component(ctx, component, data).await? {
        return Ok(true);
    }
    if crate::services::chat::delegation_card::component(ctx, component, data).await? {
        return Ok(true);
    }
    let channel_id = ids::channel_id(component.channel_id);
    if !is_model_picker_component_custom_id(&component.data.custom_id, channel_id) {
        return Ok(false);
    }

    let settings_snapshot = { data.shared.settings.read().await.clone() };
    if !crate::services::chat::provider_handles_channel(
        &turn_io(&ctx.http),
        &data.provider,
        &settings_snapshot,
        channel_id,
    )
    .await
    {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] ⏭ COMPONENT-GUARD: skipping model picker in channel {} for provider {}",
            component.channel_id,
            data.provider.as_str()
        );
        return Ok(true);
    }

    apply_model_picker(ctx, component, data).await?;
    Ok(true)
}

pub(super) async fn apply_model_picker(
    ctx: &serenity::Context,
    component: &serenity::ComponentInteraction,
    data: &Data,
) -> Result<(), Error> {
    handle_model_picker_interaction(ctx, component, data).await
}

use crate::services::discord::text_reply;
use std::sync::Arc;

use poise::CreateReply;
use poise::serenity_prelude as serenity;

use super::super::model_catalog::provider_supports_model_override;
use super::super::{Context, Error, SharedData, check_auth};
use super::config::{
    build_model_picker_components_from_snapshot, build_model_picker_embed_from_snapshot,
    effective_model_snapshot, remember_model_picker_pending,
};
use crate::services::provider::ProviderKind;

struct ModelPickerView {
    override_model: Option<String>,
    embed: serenity::CreateEmbed,
    components: Vec<serenity::CreateActionRow>,
}

async fn build_model_picker_view(
    shared: &Arc<SharedData>,
    target_channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> ModelPickerView {
    let snapshot = effective_model_snapshot(shared, target_channel_id).await;
    let pending_model = snapshot.override_model.as_deref();
    let embed = build_model_picker_embed_from_snapshot(
        &snapshot,
        provider,
        pending_model,
        None,
    );
    let components = build_model_picker_components_from_snapshot(
        &snapshot,
        target_channel_id,
        provider,
        pending_model,
    );

    ModelPickerView {
        override_model: snapshot.override_model,
        embed,
        components,
    }
}

async fn run_model_command(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    let channel_id = ctx.channel_id();

    if !provider_supports_model_override(&ctx.data().provider) {
        log_info_event!(
            "discord_command_received",
            channel_id = channel_id.get(),
            user_name = %user_name,
            command = "/model",
            provider = ctx.data().provider.as_str(),
            status = "unsupported",
        );
        text_reply::say(
            ctx,
            "Model override is unavailable for this channel’s provider.",
        )
        .await?;
        return Ok(());
    }

    log_command_received!(
        channel_id.get(),
        user_name,
        "/model",
        provider = ctx.data().provider.as_str()
    );
            let view =
                build_model_picker_view(&ctx.data().shared, channel_id, &ctx.data().provider).await;
            let posted = ctx
                .send(
                    CreateReply::default()
                        .embed(view.embed)
                        .components(view.components),
                )
                .await?
                .into_message()
                .await?;
            remember_model_picker_pending(
                &ctx.data().shared,
                posted.id,
                user_id,
                channel_id,
                view.override_model,
            );
    Ok(())
}

/// /model — Open the interactive model picker for this channel
#[poise::command(slash_command, rename = "model")]
pub(in crate::services::discord) async fn cmd_model(ctx: Context<'_>) -> Result<(), Error> {
    run_model_command(ctx).await
}

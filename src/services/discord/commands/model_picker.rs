use crate::services::discord::formatting::text_reply;
use crate::services::discord::id_bridge;

use poise::CreateReply;

use super::super::model_catalog::provider_supports_model_override;
use super::super::{Error, check_auth, formatting::Context};
use super::config::{
    build_model_picker_components_from_snapshot, build_model_picker_embed_from_snapshot,
    effective_model_snapshot, remember_model_picker_pending,
};

/// /model — Open the interactive model picker for this channel
#[poise::command(slash_command, rename = "model")]
pub(in crate::services::discord) async fn cmd_model(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = id_bridge::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    let channel_id = id_bridge::channel_id(ctx.channel_id());
    let provider = &ctx.data().provider;

    if !provider_supports_model_override(provider) {
        log_info_event!(
            "discord_command_received",
            channel_id = channel_id.get(),
            user_name = %user_name,
            command = "/model",
            provider = provider.as_str(),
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
        provider = provider.as_str()
    );
    let shared = &ctx.data().shared;
    let snapshot = effective_model_snapshot(shared, channel_id).await;
    let override_model = snapshot.override_model.clone();
    let embed = build_model_picker_embed_from_snapshot(
        &snapshot,
        provider,
        override_model.as_deref(),
        None,
    );
    let components = build_model_picker_components_from_snapshot(
        snapshot,
        channel_id,
        provider.clone(),
        override_model.clone(),
    )
    .await?;
    let posted = ctx
        .send(CreateReply::default().embed(embed).components(components))
        .await?
        .into_message()
        .await?;
    remember_model_picker_pending(
        shared,
        id_bridge::message_id(posted.id),
        user_id,
        channel_id,
        override_model,
    );
    Ok(())
}

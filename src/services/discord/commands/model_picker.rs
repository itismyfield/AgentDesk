use crate::services::chat::ids;

use poise::CreateReply;

use super::super::models::settings::save_auto_model_mode;
use super::super::{Error, check_auth, formatting::Context, formatting::text_reply};
use super::config::{
    build_model_picker_components_from_snapshot, build_model_picker_embed_from_snapshot,
    effective_model_snapshot, model_picker_auto_mode, remember_model_picker_pending,
};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
enum ModelMode {
    #[name = "auto"]
    Auto,
}

#[doc = "이 채널에서 쓸 모델을 골라요"]
#[poise::command(slash_command, rename = "model")]
pub(in crate::services::chat) async fn cmd_model(
    ctx: Context<'_>,
    #[description = "auto면 바로 오토로 바꿔요 (비우면 고르는 카드)"] mode: Option<ModelMode>,
) -> Result<(), Error> {
    let user_id = ids::user_id(ctx.author().id);
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    let channel_id = ids::channel_id(ctx.channel_id());
    if let Some(ModelMode::Auto) = mode {
        ctx.defer().await?;
        log_command_received!(channel_id.get(), user_name, "/model auto");
        let answer = save_auto_model_mode(ctx.data(), channel_id, user_id, user_name)
            .await
            .unwrap_or_else(|error| error.to_string());
        text_reply::say(ctx, answer).await?;
        return Ok(());
    }
    let selected = ctx
        .data()
        .selected_for_command(channel_id, user_id, user_name)
        .await?;
    let current = selected.as_ref().unwrap_or(ctx.data());
    let provider = &current.provider;
    let can_switch = current.can_switch_ai(channel_id).await.unwrap_or(false);

    log_command_received!(
        channel_id.get(),
        user_name,
        "/model",
        provider = provider.as_str()
    );
    let shared = &ctx.data().shared;
    let snapshot = effective_model_snapshot(&current.shared, channel_id).await;
    let auto_mode = model_picker_auto_mode(current.shared.pg_pool.as_ref(), channel_id).await;
    let override_model = snapshot
        .override_model
        .clone()
        .filter(|_| auto_mode.enabled != Some(true));
    let embed = build_model_picker_embed_from_snapshot(
        &snapshot,
        provider,
        override_model.as_deref(),
        (!can_switch).then_some("모델을 선택한 뒤 저장하세요."),
        can_switch,
        &auto_mode,
    );
    let components = build_model_picker_components_from_snapshot(
        snapshot,
        channel_id,
        provider.clone(),
        override_model,
        can_switch,
        auto_mode,
    )
    .await?;
    let posted = ctx
        .send(CreateReply::default().embed(embed).components(components))
        .await?
        .into_message()
        .await?;
    remember_model_picker_pending(
        shared,
        ids::message_id(posted.id),
        user_id,
        channel_id,
        provider.clone(),
    );
    Ok(())
}

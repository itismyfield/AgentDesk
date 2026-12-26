use super::super::formatting::send_long_message_ctx;
use super::super::{Context, Error, check_auth};

mod reports;
mod session_details;
mod status_all;

pub(in crate::services::discord) use reports::{
    build_health_report, build_queue_report, build_status_report,
};

/// /health — Show runtime health summary
#[poise::command(slash_command, rename = "health")]
pub(in crate::services::discord) async fn cmd_health(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, "/health");

    run_health(ctx).await
}

pub(super) async fn run_health(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let text =
        build_health_report(&ctx.data().shared, &ctx.data().provider, ctx.channel_id()).await;
    send_long_message_ctx(ctx, &text).await
}

/// /status — Show concise per-channel runtime state
#[poise::command(slash_command, rename = "status")]
pub(in crate::services::discord) async fn cmd_status(
    ctx: Context<'_>,
    #[description = "Show all visible channels"] all: Option<bool>,
) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, "/status");
    if all == Some(true) {
        ctx.defer_ephemeral().await?;
        let text = status_all::report(ctx)
            .await
            .inspect_err(|error| tracing::warn!(%error, "status all could not read channels"))
            .unwrap_or_else(|_| "채널 상태를 읽지 못했습니다.".into());
        let reply = poise::CreateReply::default().content(text).ephemeral(true);
        crate::services::discord::text_reply::send(ctx, reply).await?;
        return Ok(());
    }
    run_status(ctx).await
}

pub(super) async fn run_status(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let text =
        build_status_report(&ctx.data().shared, &ctx.data().provider, ctx.channel_id()).await;
    send_long_message_ctx(ctx, &text).await
}

/// /queue — Show pending intervention queue state
#[poise::command(slash_command, rename = "queue")]
pub(in crate::services::discord) async fn cmd_queue(
    ctx: Context<'_>,
    #[description = "Show all channels (omit for current channel only)"] all: Option<bool>,
) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    log_command_received!(ctx.channel_id().get(), user_name, "/queue");

    let show_all = all.unwrap_or(false);
    let text = build_queue_report(
        &ctx.data().shared,
        &ctx.data().provider,
        ctx.channel_id(),
        show_all,
    )
    .await;
    send_long_message_ctx(ctx, &text).await?;
    Ok(())
}

#[cfg(test)]
mod recovery_command_tests;

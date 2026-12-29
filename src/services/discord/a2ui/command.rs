use super::DiscordMessage;
use crate::domain::message_split::byte_index_at_discord_message_units;
use crate::services::discord::shared_state::CommandReport;
use crate::services::discord::{
    Data, Error, check_auth,
    formatting::{Context, text_reply},
    id_bridge,
    picker_components::ephemeral_reply,
};
use poise::serenity_prelude as discord;
use serde_json::json;
use std::time::{Duration, Instant};

const DETAILS: &str = "agentdesk:report-details";
const NODE_DETAILS: &str = "agentdesk:node-details";
pub(crate) fn route(id: &str) -> Option<&'static str> {
    match id {
        DETAILS => Some("status"),
        NODE_DETAILS => Some("node"),
        _ => None,
    }
}
const TTL: Duration = Duration::from_secs(1800);

pub(crate) async fn reply(
    ctx: Context<'_>,
    text: &str,
    details: Option<String>,
    rows: Vec<discord::CreateActionRow>,
) -> Result<discord::MessageId, Error> {
    report(ctx, text, None, details, rows).await
}

pub(crate) async fn report(
    ctx: Context<'_>,
    text: &str,
    environment: Option<&str>,
    mut details: Option<String>,
    mut rows: Vec<discord::CreateActionRow>,
) -> Result<discord::MessageId, Error> {
    let end = byte_index_at_discord_message_units(text, 1950);
    let short;
    let front = if end < text.len() {
        details.get_or_insert_with(|| text.to_owned());
        short = format!("{}…", &text[..end]);
        &short
    } else {
        text
    };
    if details.is_some() {
        rows.push(discord::CreateActionRow::Buttons(vec![
            discord::CreateButton::new(if ctx.command().name == "node" {
                NODE_DETAILS
            } else {
                DETAILS
            })
            .label("자세히")
            .style(discord::ButtonStyle::Secondary),
        ]));
    }
    let mut parts = vec![json!({"type":10,"content":front})];
    if let Some(environment) = environment {
        let item = json!({"label":"실행 환경","expanded":false,"components":[{"type":10,"content":environment}]});
        parts.push(json!({"type":24,"items":[item]}));
    }
    parts.extend(rows.iter().map(|row| json!(row)));
    let card = DiscordMessage::container(parts, json!({"parse":[]}));
    let id = if let poise::Context::Application(app) = ctx
        && let Ok(message) = ctx
            .http()
            .edit_original_interaction_response(&app.interaction.token, &card, vec![])
            .await
    {
        message.id
    } else {
        let private = matches!(ctx, poise::Context::Application(app) if app.args.iter().any(|arg| arg.name == "all" && matches!(arg.value, discord::ResolvedValue::Boolean(true))));
        let plain = poise::CreateReply::default()
            .ephemeral(private)
            .content(
                environment.map_or_else(|| front.to_owned(), |body| format!("{front}\n{body}")),
            )
            .components(rows)
            .allowed_mentions(discord::CreateAllowedMentions::new());
        text_reply::send(ctx, plain).await?.id().await?
    };
    if let Some(body) = details {
        let reports = &ctx.data().shared.dispatch.command_reports;
        reports.retain(|_, d| d.created.elapsed() < TTL);
        reports.insert(
            (
                id_bridge::channel_id(ctx.channel_id()),
                id_bridge::message_id(id),
            ),
            CommandReport {
                owner: id_bridge::user_id(ctx.author().id),
                created: Instant::now(),
                body,
            },
        );
    }
    Ok(id)
}

pub(crate) async fn open(
    ctx: &discord::Context,
    event: &discord::ComponentInteraction,
    data: &Data,
) -> Result<(), Error> {
    let user = &event.user;
    if !check_auth(
        id_bridge::user_id(user.id),
        &user.name,
        &data.shared,
        &data.token,
    )
    .await
    {
        return ephemeral_reply(ctx, event, "이 봇을 사용할 권한이 없어요.").await;
    }
    let key = (
        id_bridge::channel_id(event.channel_id),
        id_bridge::message_id(event.message.id),
    );
    let report = data
        .shared
        .dispatch
        .command_reports
        .get(&key)
        .filter(|d| d.created.elapsed() < TTL)
        .map(|d| (d.owner, d.body.clone()));
    let Some((owner, body)) = report else {
        return ephemeral_reply(ctx, event, "기한이 지났어요. 명령을 다시 실행해 주세요.").await;
    };
    if owner != id_bridge::user_id(user.id) {
        return ephemeral_reply(ctx, event, "명령을 실행한 사람만 자세히 볼 수 있어요.").await;
    }
    let reply = text_reply::response()
        .ephemeral(true)
        .allowed_mentions(discord::CreateAllowedMentions::new());
    let reply = if body.encode_utf16().count() <= 2000 {
        reply.content(body)
    } else {
        reply.add_file(discord::CreateAttachment::bytes(
            body.into_bytes(),
            "상세.txt",
        ))
    };
    event
        .create_response(ctx, discord::CreateInteractionResponse::Message(reply))
        .await?;
    Ok(())
}

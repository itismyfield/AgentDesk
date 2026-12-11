use poise::serenity_prelude as discord;
use sqlx::PgPool;

use crate::db::decisions::{
    discussion as store,
    requests::{self, RequestRow},
};
use crate::services::discord::{Data, Error};
use crate::services::manual_steer::action_handle::ActionHandle;

use super::{
    publication::{self, BUTTON},
    worker,
};

pub(in crate::services::discord) async fn component(
    ctx: &discord::Context,
    click: &discord::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !click.data.custom_id.starts_with(BUTTON) {
        return Ok(false);
    }
    let ack = click
        .create_response(
            ctx,
            discord::CreateInteractionResponse::Defer(
                discord::CreateInteractionResponseMessage::new().ephemeral(true),
            ),
        )
        .await;
    let result = select(ctx, click, data).await;
    let message = match result {
        Ok(true) => "선택을 기록했습니다.",
        Ok(false) => "이 요청에서는 선택을 받을 수 없습니다.",
        Err(error) => {
            tracing::warn!(%error, interaction = %click.id, "decision selection could not be recorded");
            "선택 기록을 확인하지 못했습니다. 다시 시도해 주세요."
        }
    };
    ack?;
    click
        .edit_response(
            ctx,
            discord::EditInteractionResponse::new().content(message),
        )
        .await?;
    Ok(true)
}

async fn select(
    ctx: &discord::Context,
    click: &discord::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    let owner = publication::owner(&data.shared).await;
    if click.user.bot
        || click.message.author.id != ctx.cache.current_user().id
        || owner != Some(click.user.id)
        || ActionHandle::parse_namespaced_id(&click.data.custom_id, BUTTON).is_err()
    {
        return Ok(false);
    }
    let Some(pool) = &data.shared.pg_pool else {
        return Ok(false);
    };
    let item = store::thread_request(
        pool,
        click.channel_id.get(),
        click.message.author.id.get(),
        click.application_id.get(),
        Some(click.message.id.get()),
    )
    .await?;
    let Some(item) = item else { return Ok(false) };
    let Some(index) = item
        .button_handles
        .iter()
        .position(|id| *id == click.data.custom_id)
    else {
        return Ok(false);
    };
    let Some(request) = requests::load(pool, item.request_id, None).await? else {
        return Ok(false);
    };
    admit(
        pool,
        &request,
        (owner.ok_or("decision owner unavailable")?, click.user.id),
        Some(index),
        click.id.get(),
        "",
    )
    .await
}

pub(in crate::services::discord) async fn reply(
    ctx: &discord::Context,
    message: &discord::Message,
    data: &Data,
) -> Result<(), Error> {
    let Some(owner) = publication::owner(&data.shared).await else {
        return Ok(());
    };
    if !is_reply(message, owner) {
        return Ok(());
    }
    let (Some(pool), Some(app)) = (&data.shared.pg_pool, ctx.http.application_id()) else {
        return Ok(());
    };
    let item = store::thread_request(
        pool,
        message.channel_id.get(),
        ctx.cache.current_user().id.get(),
        app.get(),
        None,
    )
    .await?;
    let Some(item) = item else { return Ok(()) };
    let Some(request) = requests::load(pool, item.request_id, None).await? else {
        return Ok(());
    };
    record_reply(pool, &request, message, owner).await
}

fn is_reply(message: &discord::Message, owner: discord::UserId) -> bool {
    message.author.id == owner
        && !message.author.bot
        && message.webhook_id.is_none()
        && !message.content.trim().is_empty()
}

async fn record_reply(
    pool: &PgPool,
    request: &RequestRow,
    message: &discord::Message,
    owner: discord::UserId,
) -> Result<(), Error> {
    if is_reply(message, owner) {
        let index = classify(request, message.content.trim());
        admit(
            pool,
            request,
            (owner, message.author.id),
            index,
            message.id.get(),
            &message.content,
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn catch_up(
    pool: &PgPool,
    http: &discord::Http,
    item: &store::Thread,
    request: &RequestRow,
    owner: discord::UserId,
) -> Result<(), Error> {
    let channel: discord::ChannelId = item
        .forum_thread_id
        .as_deref()
        .ok_or("decision thread unavailable")?
        .parse()?;
    let cursor: discord::MessageId = item
        .reply_cursor
        .as_deref()
        .or(item.forum_message_id.as_deref())
        .ok_or("decision starter unavailable")?
        .parse()?;
    let mut before = None;
    let mut newer = Vec::new();
    loop {
        let mut query = discord::GetMessages::new().limit(100);
        if let Some(before) = before {
            query = query.before(before);
        }
        let page = channel.messages(http, query).await?;
        let oldest = page.iter().map(|message| message.id).min();
        let more = page.len() == 100 && oldest.is_some_and(|id| id > cursor);
        newer.extend(page.into_iter().filter(|message| message.id > cursor));
        if !more {
            break;
        }
        before = oldest;
    }
    newer.sort_unstable_by_key(|message| message.id);
    for message in &newer {
        record_reply(pool, request, message, owner).await?;
    }
    if let Some(high) = newer.last() {
        store::save_cursor(pool, item.request_id, high.id.get()).await?;
    }
    Ok(())
}

pub(super) fn classify(request: &RequestRow, content: &str) -> Option<usize> {
    let number = content.strip_suffix('번').unwrap_or(content);
    request
        .options
        .iter()
        .enumerate()
        .find_map(|(index, option)| {
            (number == (index + 1).to_string()
                || content == option.label
                || option.key.as_deref() == Some(content))
            .then_some(index)
        })
}

pub(super) async fn admit(
    pool: &PgPool,
    request: &RequestRow,
    (owner, actor): (discord::UserId, discord::UserId),
    index: Option<usize>,
    source: u64,
    message: &str,
) -> Result<bool, Error> {
    if owner != actor {
        return Ok(false);
    }
    let text = match index {
        Some(index) => {
            let option = request
                .options
                .get(index)
                .ok_or("decision option unavailable")?;
            let chance = publication::recommendation(option.recommendation_percent);
            format!(
                "[사용자 결정 ref={}] {} → 선택: {} ({chance})",
                request.request_ref, request.title, option.label
            )
        }
        None => format!(
            "[사용자 의견 ref={}] {} → 선택지 밖 의견: {message}",
            request.request_ref, request.title
        ),
    };
    let admitted = store::admit(
        pool,
        request,
        actor.get(),
        index.map(|index| index as i16 + 1),
        source,
        &text,
    )
    .await?;
    if admitted {
        worker::wake();
    }
    Ok(admitted)
}

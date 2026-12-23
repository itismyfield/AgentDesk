use crate::services::discord::text_reply;

use poise::serenity_prelude as discord;
use sqlx::PgPool;

use super::publication::Audience;
use super::{followup, publication, runtime};
use crate::db::decisions::discussion::{self as store, Admission, Source};
use crate::db::decisions::requests::{self, Lifecycle, RequestRow};
use crate::services::discord::{Data, Error, SharedData};
use crate::services::tui_input::human_frame::author_name;

const PAGE: u8 = 100;

pub(in crate::services::discord) async fn component(
    ctx: &discord::Context,
    click: &discord::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !click.data.custom_id.starts_with(publication::BUTTON) {
        return Ok(false);
    }
    let ack = click.defer_ephemeral(ctx).await;
    let answer = match select(click, &data.shared).await {
        Ok(Selection::Recorded) => "선택을 기록했습니다.".to_owned(),
        Ok(Selection::Previous(ordinal, label)) => {
            format!("이미 기록된 선택은 {ordinal}번 「{label}」입니다.")
        }
        Ok(Selection::Refused) => "이 요청에서는 선택을 받을 수 없습니다.".to_owned(),
        Err(error) => {
            tracing::warn!(%error, interaction = %click.id, "decision selection not recorded");
            "선택 기록을 확인하지 못했습니다. 다시 시도해 주세요.".to_owned()
        }
    };
    ack?;
    let edit = text_reply::edit().content(answer);
    click.edit_response(ctx, edit).await?;
    Ok(true)
}

#[derive(Debug, PartialEq)]
pub(super) enum Selection {
    Recorded,
    Previous(i16, String),
    Refused,
}

pub(super) async fn select(
    click: &discord::ComponentInteraction,
    shared: &SharedData,
) -> Result<Selection, Error> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(Selection::Refused);
    };
    let Some(request) = requests::of_thread(pool, click.channel_id.get()).await? else {
        return Ok(Selection::Refused);
    };
    let audience = Audience::of(shared, &request).await;
    if !audience.is_some_and(|audience| audience.admits(&click.user)) {
        return Ok(Selection::Refused);
    }
    let known = |id: &Option<String>, seen: u64| id.as_deref() == Some(seen.to_string().as_str());
    let starter = known(
        &request.publication.forum_message_id,
        click.message.id.get(),
    ) && known(&request.provider_bot_id, click.message.author.id.get())
        && known(&request.provider_application_id, click.application_id.get());
    let index = (request.button_handles.iter()).position(|id| *id == click.data.custom_id);
    let Some(index) = index.filter(|_| starter) else {
        return Ok(Selection::Refused);
    };
    let input = (by(&click.user), Source::Discord(click.id.get()));
    Ok(match admit(pool, &request, input, Some(index), "").await? {
        Admission::Recorded(_) => Selection::Recorded,
        Admission::AlreadySelected(ordinal) => {
            let option = request
                .options
                .get(usize::try_from(ordinal - 1)?)
                .ok_or("decision option unavailable")?;
            Selection::Previous(ordinal, option.label.clone())
        }
        _ => Selection::Refused,
    })
}

pub(in crate::services::discord) async fn reply(
    message: &discord::Message,
    data: &Data,
) -> Result<(), Error> {
    if let Some(pool) = data.shared.pg_pool.as_ref()
        && let Some(request) = requests::of_thread(pool, message.channel_id.get()).await?
        && let Some(audience) = Audience::of(&data.shared, &request).await
    {
        record(pool, &request, message, audience).await?;
    }
    Ok(())
}

async fn record(
    pool: &PgPool,
    request: &RequestRow,
    message: &discord::Message,
    audience: Audience,
) -> Result<(), Error> {
    let said = message.content.trim();
    if !audience.admits(&message.author) || message.webhook_id.is_some() || said.is_empty() {
        return Ok(());
    }
    let source = Source::Discord(message.id.get());
    let index = classify(request, said);
    let input = (by(&message.author), source);
    admit(pool, request, input, index, &message.content).await?;
    Ok(())
}

pub(super) async fn catch_up(
    pool: &PgPool,
    http: &discord::Http,
    request: &RequestRow,
    audience: Audience,
) -> Result<(), Error> {
    let posted = followup::unconfirmed(pool, request.request_id).await?;
    if request.lifecycle != Lifecycle::Open && posted.is_empty() {
        return Ok(());
    }
    let thread: discord::ChannelId = publication::parsed(&request.publication.forum_thread_id)?;
    let from = (request.scan_cursor.as_ref()).or(request.publication.forum_message_id.as_ref());
    let mut cursor: discord::MessageId = publication::parsed(&from.cloned())?;
    loop {
        let query = discord::GetMessages::new().after(cursor).limit(PAGE);
        let mut page = thread.messages(http, query).await?;
        page.sort_unstable_by_key(|message| message.id);
        for message in &page {
            followup::confirm(pool, &posted, message).await?;
            record(pool, request, message, audience).await?;
        }
        let Some(last) = page.last() else { break };
        cursor = last.id;
        store::scanned(pool, request.request_id, Some(cursor.get())).await?;
        if page.len() < PAGE as usize {
            break;
        }
    }
    store::scanned(pool, request.request_id, None).await?;
    Ok(())
}

pub(super) fn classify(request: &RequestRow, said: &str) -> Option<usize> {
    let number = said.strip_suffix('번').unwrap_or(said);
    (request.options.iter().enumerate()).position(|(index, option)| {
        number == (index + 1).to_string()
            || said == option.label
            || option.key.as_deref() == Some(said)
    })
}

fn by(user: &discord::User) -> (u64, &str) {
    (user.id.get(), user.display_name())
}

pub(crate) async fn admit(
    pool: &PgPool,
    request: &RequestRow,
    ((actor, name), source): ((u64, &str), Source),
    index: Option<usize>,
    said: &str,
) -> Result<Admission, Error> {
    let title = &request.title;
    let asked = format!(
        "ref={} · {} (ID: {actor})",
        request.request_ref,
        author_name(name, actor)
    );
    let text = match index {
        Some(index) => {
            let option = request
                .options
                .get(index)
                .ok_or("decision option unavailable")?;
            let chance = publication::recommendation(option.recommendation_percent);
            format!(
                "[사용자 결정 {asked}] {title} → 선택: {} ({chance})",
                option.label
            )
        }
        None if request.record_only => said.to_string(),
        None => format!("[사용자 의견 {asked}] {title} → 선택지 밖 의견: {said}"),
    };
    let ordinal = index.map(|index| index as i16 + 1);
    let admission = store::admit(pool, request, (actor, source), ordinal, &text).await?;
    if matches!(admission, Admission::Recorded(_)) {
        runtime::wake();
    }
    Ok(admission)
}

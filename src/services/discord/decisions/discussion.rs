use crate::services::chat::formatting::text_reply;

use poise::serenity_prelude as discord;
use sqlx::PgPool;

use super::publication::Audience;
use super::{followup, publication, runtime};
use crate::db::decisions::discussion::{self as store, Admission, Source};
use crate::db::decisions::requests::{self, Lifecycle, RequestRow};
use crate::services::chat::settings::bot_settings_allow_channel;
use crate::services::chat::{Data, Error, SharedData};
use crate::services::tui_input::human_frame::author_name;

const PAGE: u8 = 100;
pub(in crate::services::chat) const RECORDED: &str = "선택을 기록했어요.";
pub(in crate::services::chat) const REFUSED: &str = "지금은 이 선택을 받을 수 없어요.";

async fn clicked(
    pool: &PgPool,
    click: &discord::ComponentInteraction,
) -> Result<Option<RequestRow>, sqlx::Error> {
    if click.guild_id.is_none() {
        requests::of_dm(pool, click.channel_id.get(), click.message.id.get()).await
    } else {
        requests::of_thread(pool, click.channel_id.get()).await
    }
}

pub async fn owned(click: &discord::ComponentInteraction, shared: &SharedData) -> bool {
    if !click.data.custom_id.starts_with(publication::BUTTON) {
        return false;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    let Ok(Some(request)) = clicked(pool, click).await else {
        return false;
    };
    if request.provider_application_id.as_deref() != Some(click.application_id.to_string().as_str())
        || request.provider_bot_id.as_deref() != Some(click.message.author.id.to_string().as_str())
    {
        return false;
    }
    let settings = shared.settings.read().await;
    request
        .logical_channel_id
        .parse()
        .is_ok_and(|logical| bot_settings_allow_channel(&settings, logical))
}

pub async fn component(
    ctx: &discord::Context,
    click: &discord::ComponentInteraction,
    data: &Data,
) -> Result<bool, Error> {
    if !click.data.custom_id.starts_with(publication::BUTTON) {
        return Ok(false);
    }
    let ack = click.defer_ephemeral(ctx).await;
    let answer = match select(click, &data.shared).await {
        Ok(Selection::Recorded) => RECORDED.to_owned(),
        Ok(Selection::Undecided) => {
            "아직 확정하지 않았어요. 목록에서 고른 뒤 `이대로 결정`을 눌러 주세요.".to_owned()
        }
        Ok(Selection::Previous(held)) => format!("이미 {held} 선택을 기록했어요."),
        Ok(Selection::Refused) => REFUSED.to_owned(),
        Err(error) => {
            tracing::warn!(%error, interaction = %click.id, "decision selection not recorded");
            "선택을 기록했는지 확인하지 못했어요. 다시 시도해 주세요.".to_owned()
        }
    };
    ack?;
    let edit = text_reply::edit().content(answer);
    click.edit_response(ctx, edit).await?;
    Ok(true)
}

#[derive(Debug, PartialEq)]
pub enum Selection {
    Recorded,
    Undecided,
    Previous(String),
    Refused,
}

pub async fn select(
    click: &discord::ComponentInteraction,
    shared: &SharedData,
) -> Result<Selection, Error> {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Ok(Selection::Refused);
    };
    let Some(request) = clicked(pool, click).await? else {
        return Ok(Selection::Refused);
    };
    let audience = Audience::of(shared, &request).await;
    let dm = request.place == "dm";
    if request.post_deleted
        || !audience.is_some_and(|audience| {
            audience.admits(&click.user) && (!dm || audience.recipient == Some(click.user.id))
        })
    {
        return Ok(Selection::Refused);
    }
    let known = |id: &Option<String>, seen: u64| id.as_deref() == Some(seen.to_string().as_str());
    let starter = known(
        if dm {
            &request.dm_message_id
        } else {
            &request.publication.forum_message_id
        },
        click.message.id.get(),
    ) && known(&request.provider_bot_id, click.message.author.id.get())
        && known(&request.provider_application_id, click.application_id.get());
    let index = (request.button_handles.iter()).position(|id| *id == click.data.custom_id);
    let Some(index) = index.filter(|_| starter) else {
        return Ok(Selection::Refused);
    };
    let source = if let Some(digest) = &request.work_digest {
        let Some(ctx) = crate::services::chat::outbound::bot_http::context(&shared.http) else {
            return Ok(Selection::Refused);
        };
        if index > 1
            || !matches!(
                click.data.kind,
                discord::ComponentInteractionDataKind::Button
            )
            || shared.settings.read().await.owner_user_id != Some(click.user.id.get())
            || !click
                .data
                .custom_id
                .starts_with(&format!("{}{digest}:", publication::BUTTON))
            || !publication::verified_card(&ctx.http, click.user.id, &request, index).await?
        {
            return Ok(Selection::Refused);
        }
        Source::Button(click.id.get())
    } else {
        Source::Discord(click.id.get())
    };
    let open = request.lifecycle == Lifecycle::Open;
    let picks = match (&click.data.kind, index) {
        _ if !request.multiple => vec![index as i16 + 1],
        (discord::ComponentInteractionDataKind::StringSelect { values }, 0) if open => {
            let draft: Result<Vec<i16>, _> = values.iter().map(|value| value.parse()).collect();
            let draft = draft?;
            if draft
                .iter()
                .any(|n| *n < 1 || *n as usize > request.options.len())
            {
                return Ok(Selection::Refused);
            }
            if !store::draft(pool, &request, &draft).await? {
                let now = requests::load(pool, request.request_id).await?;
                return Ok(match now.and_then(|r| r.selected_options) {
                    Some(held) => Selection::Previous(publication::names(&request, &held)),
                    None => Selection::Refused,
                });
            }
            runtime::wake();
            return Ok(Selection::Undecided);
        }
        (_, 1) if open && request.draft.is_empty() => return Ok(Selection::Undecided),
        (_, 0 | 1) => request.draft.clone(),
        (_, 2) => (1..)
            .zip(&request.options)
            .filter_map(|(n, option)| option.recommended.then_some(n))
            .collect(),
        (_, 3) => Vec::new(),
        _ => return Ok(Selection::Refused),
    };
    let input = (by(&click.user), source);
    let admission = admit(pool, &request, input, Some(&picks), "").await?;
    Ok(match admission {
        Admission::Recorded(_) => Selection::Recorded,
        Admission::AlreadySelected(held) if request.multiple => {
            Selection::Previous(publication::names(&request, &held))
        }
        Admission::AlreadySelected(held) => {
            let label = &request.options[held[0] as usize - 1].label;
            Selection::Previous(format!("{}번 「{label}」", held[0]))
        }
        _ => Selection::Refused,
    })
}

pub async fn reply(message: &discord::Message, data: &Data) -> Result<(), Error> {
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
    if request.post_deleted
        || !audience.admits(&message.author)
        || message.webhook_id.is_some()
        || said.is_empty()
    {
        return Ok(());
    }
    let source = Source::Discord(message.id.get());
    let picks = classify(request, said);
    let input = (by(&message.author), source);
    let admission = admit(pool, request, input, picks.as_deref(), &message.content).await?;
    let taken = matches!(
        admission,
        Admission::Recorded(_) | Admission::Repeated { .. }
    );
    if taken && !message.attachments.is_empty() {
        followup::notify_files_dropped(pool, request.request_id, message.id).await?;
    }
    Ok(())
}

pub async fn catch_up(
    pool: &PgPool,
    http: &discord::Http,
    request: &RequestRow,
    audience: Audience,
) -> Result<(), Error> {
    let dm = request.place == "dm";
    let posted = followup::unconfirmed(pool, request.request_id, &request.place).await?;
    if (dm || request.lifecycle != Lifecycle::Open) && posted.is_empty() {
        return Ok(());
    }
    let thread: discord::ChannelId = publication::parsed(if dm {
        &request.dm_channel_id
    } else {
        &request.publication.forum_thread_id
    })?;
    let from = if dm {
        request.dm_message_id.as_ref()
    } else {
        request
            .scan_cursor
            .as_ref()
            .or(request.publication.forum_message_id.as_ref())
    };
    let mut cursor: discord::MessageId = publication::parsed(&from.cloned())?;
    loop {
        let query = discord::GetMessages::new().after(cursor).limit(PAGE);
        let mut page =
            match adk_runtime::services::discord_http::admitted(thread.messages(http, query)).await
            {
                Err(error)
                    if crate::services::chat::http::is_missing_message_or_channel(&error) =>
                {
                    return Ok(
                        store::close_deleted_post(pool, request.request_id, &request.place).await?,
                    );
                }
                result => result?,
            };
        page.sort_unstable_by_key(|message| message.id);
        for message in &page {
            if request.provider_bot_id.as_deref() == Some(message.author.id.to_string().as_str()) {
                followup::confirm(pool, &posted, message).await?;
            }
            if !dm {
                record(pool, request, message, audience).await?;
            }
        }
        let Some(last) = page.last() else { break };
        cursor = last.id;
        if !dm {
            store::scanned(pool, request.request_id, Some(cursor.get())).await?;
        }
        if page.len() < PAGE as usize {
            break;
        }
    }
    if !dm {
        store::scanned(pool, request.request_id, None).await?;
    }
    Ok(())
}

pub fn classify(request: &RequestRow, said: &str) -> Option<Vec<i16>> {
    let pick = |said: &str| -> Option<i16> {
        let number = said.strip_suffix('번').unwrap_or(said);
        (1..).zip(&request.options).find_map(|(n, option)| {
            (number == n.to_string() || said == option.label || option.key.as_deref() == Some(said))
                .then_some(n)
        })
    };
    match request.multiple {
        true => said.split(',').map(|part| pick(part.trim())).collect(),
        false => Some(vec![pick(said)?]),
    }
}

fn by(user: &discord::User) -> (u64, &str) {
    (user.id.get(), user.display_name())
}

pub async fn admit(
    pool: &PgPool,
    request: &RequestRow,
    ((actor, name), source): ((u64, &str), Source),
    picks: Option<&[i16]>,
    said: &str,
) -> Result<Admission, Error> {
    if request.work_digest.is_some() && !matches!(source, Source::Button(_)) {
        return Ok(Admission::Closed);
    }
    let title = &request.title;
    let asked = format!(
        "ref={} · {} (ID: {actor})",
        request.request_ref,
        author_name(name, actor)
    );
    let text = match picks {
        Some([1]) if request.work_digest.is_some() => {
            adk_runtime::services::remote_agent_mailbox::work::input(&request.context)
        }
        Some(picks) if request.multiple => {
            let names = publication::names(request, picks);
            format!("[사용자 결정 {asked}] {title} → 선택: {names}")
        }
        Some(picks) => {
            let option = &request.options[picks[0] as usize - 1];
            let chance = publication::recommendation(option.recommendation_percent);
            format!(
                "[사용자 결정 {asked}] {title} → 선택: {} ({chance})",
                option.label
            )
        }
        None if request.record_only => said.to_string(),
        None => format!("[사용자 의견 {asked}] {title} → 선택지 밖 의견: {said}"),
    };
    let admission = store::admit(pool, request, (actor, source), picks, &text).await?;
    if matches!(admission, Admission::Recorded(_)) {
        runtime::wake();
    }
    Ok(admission)
}

use super::*;
use crate::db::chat_cards::app::{self, AppCard, Cursor, LIST_LIMIT, Listed};
use crate::services::chat::questions::{Press, Refused};
use std::collections::HashMap;

const PAGE: usize = 20;

async fn questions(pool: &PgPool) -> Result<Vec<AppCard>, Refused> {
    #[cfg(unix)]
    let mut cards = crate::services::chat::questions::record::app_cards(pool).await?;
    #[cfg(not(unix))]
    let mut cards: Vec<AppCard> = Vec::new();
    cards.retain(|card| held(card.parent, &card.agent_id, &card.provider));
    Ok(cards)
}

fn newest_first(a: (DateTime<Utc>, &str), b: (DateTime<Utc>, &str)) -> std::cmp::Ordering {
    b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1))
}

fn held(parent: i64, agent: &str, provider: &str) -> bool {
    binding(ChannelId::new(parent as u64))
        .is_some_and(|(a, p)| a == agent && p.as_str() == provider)
}

pub async fn sync(
    pool: &PgPool,
    known: &HashMap<String, String>,
    after: Option<&Cursor>,
) -> Result<(Vec<Listed>, Vec<AppCard>, bool), Refused> {
    let shown = |card: &Listed| held(card.parent, &card.agent_id, &card.provider);
    let mut questions = questions(pool).await?;
    let mut listed = app::newest(pool, after, shown).await?;
    listed.extend(questions.iter().map(AppCard::listed).filter(|card| {
        after.is_none_or(|(at, token)| {
            newest_first((*at, token), (card.created_at, &card.card_token)).is_lt()
        })
    }));
    listed
        .sort_by(|a, b| newest_first((a.created_at, &a.card_token), (b.created_at, &b.card_token)));
    listed.truncate(LIST_LIMIT + 1);
    let mut changed: Vec<_> = listed
        .iter()
        .take(LIST_LIMIT)
        .filter(|card| known.get(&card.card_token) != Some(&card.mark))
        .map(|card| card.card_token.as_str())
        .collect();
    let more = changed.len() > PAGE;
    changed.truncate(PAGE);
    let mut cards = app::read(pool, &changed).await?;
    cards.retain(|card| held(card.parent, &card.agent_id, &card.provider));
    questions.retain(|card| changed.contains(&card.card_token.as_str()));
    cards.extend(questions);
    cards
        .sort_by(|a, b| newest_first((a.created_at, &a.card_token), (b.created_at, &b.card_token)));
    Ok((listed, cards, more))
}

pub async fn read(pool: &PgPool, token: &str) -> Result<AppCard, Refused> {
    let found = app::read(pool, &[token]).await?.pop();
    if let Some(card) = found {
        return Some(card)
            .filter(|card| held(card.parent, &card.agent_id, &card.provider))
            .ok_or(Refused::Unknown);
    }
    let mut questions = questions(pool).await?.into_iter();
    questions
        .find(|card| card.card_token == token)
        .ok_or(Refused::Unknown)
}

async fn runtime(registry: Option<&HealthRegistry>, parent: i64) -> Option<Arc<SharedData>> {
    let parent = ChannelId::new(parent as u64);
    let (_, provider) = binding(parent)?;
    registry?
        .shared_for_provider_on_channel(&provider, parent)
        .await
}

async fn settled(pool: &PgPool, press: (&str, &str), won: bool) -> Result<AppCard, Refused> {
    let now = read(pool, press.0).await?;
    match won || now.answer_request.as_deref() == Some(press.1) {
        true => Ok(now),
        false => Err(Refused::Changed),
    }
}

pub async fn chart(pool: &PgPool, token: &str, index: usize) -> Result<Vec<u8>, Refused> {
    let card = read(pool, token).await?;
    let charts = Surface::publication(&card.snapshot)?.charts()?;
    let chart = charts.get(index).ok_or(Refused::Unknown)?;
    chart
        .png()
        .map_err(|error| Refused::Unavailable(error.into()))
}

pub async fn press(
    pool: &PgPool,
    registry: Option<&HealthRegistry>,
    owner: u64,
    press: Press<'_>,
) -> Result<AppCard, Refused> {
    let row = read(pool, press.card).await?;
    if row.channel_id as u64 != press.channel {
        return Err(Refused::Unknown);
    }
    if row.answer_request.as_deref() == Some(press.request) {
        return Ok(row);
    }
    match row.state.as_str() {
        "expired" => return Err(Refused::Expired),
        "view" | "withdrawn" | "answered" => return Err(Refused::Ended),
        "open" if row.revision == press.revision => {}
        _ => return Err(Refused::Changed),
    }
    #[cfg(unix)]
    if row.tool_question {
        let access = runtime(registry, row.parent)
            .await
            .and_then(|shared| shared.choice_access(ChannelId::new(press.channel)))
            .ok_or_else(|| Refused::Unavailable("discord client unavailable".into()))?;
        let taken = (press.card, press.request);
        let won = crate::services::chat::questions::accept::app_answer(pool, access, owner, press)
            .await?;
        return settled(pool, taken, won).await;
    }
    let surface = Surface::publication(&row.snapshot)?;
    let index = surface.index_of(press.component).ok_or(Refused::Invalid)?;
    if matches!(surface.controls()?.get(index), Some(Control::Copy { .. })) {
        return Err(Refused::Invalid);
    }
    let size = match &press.input {
        Input::Button => Ok(0),
        Input::Choice { values } => serde_json::to_vec(values).map(|bytes| bytes.len()),
        Input::Form { values } => serde_json::to_vec(values).map(|bytes| bytes.len()),
    };
    if size.map_err(|_| Refused::Invalid)? > crate::services::chat::a2ui::CARD_BYTES {
        return Err(Refused::Invalid);
    }
    let token = row.card_token.as_str();
    let at = At {
        token,
        revision: row.revision,
        index,
        channel: ChannelId::new(press.channel),
        message: MessageId::new(row.card_message_id as u64),
    };
    let Some(card) = open(pool, at, &row.provider, bound).await? else {
        return settled(pool, (token, press.request), false).await;
    };
    let by = By::App {
        owner,
        request: press.request,
    };
    let won = match accept(pool, by, card, press.input).await? {
        Receipt::Recorded(_) => true,
        Receipt::Lost => false,
        Receipt::Invalid => return Err(Refused::Invalid),
    };
    if won && let Some(shared) = runtime(registry, row.parent).await {
        let (pool, token) = (pool.clone(), token.to_owned());
        tokio::spawn(async move {
            if let Err(error) = shared.deliver_card_answer(&pool, &token).await {
                tracing::warn!(%error, "app answer delivery deferred");
            }
        });
    }
    settled(pool, (token, press.request), won).await
}

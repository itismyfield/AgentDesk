use super::*;
use crate::db::chat_cards::app::{self, AppCard, Cursor, LIST_LIMIT, Listed};
use std::collections::HashMap;

const PAGE: usize = 20;

#[derive(Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Input {
    Button,
    Choice {
        values: Vec<String>,
    },
    Form {
        values: serde_json::Map<String, Value>,
    },
}

pub struct Press<'a> {
    pub card: &'a str,
    pub request: &'a str,
    pub channel: u64,
    pub revision: i64,
    pub component: &'a str,
    pub input: Input,
}

pub enum Refused {
    Unknown,
    Changed,
    Ended,
    Expired,
    Invalid,
    Unavailable(Error),
}

impl From<Error> for Refused {
    fn from(error: Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for Refused {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

impl From<SurfaceError> for Refused {
    fn from(error: SurfaceError) -> Self {
        Self::Unavailable(error.into())
    }
}

async fn questions(pool: &PgPool) -> Result<Vec<AppCard>, Refused> {
    #[cfg(unix)]
    let mut cards = crate::services::chat::session_choice::app_cards(pool).await?;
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
    let surface = Surface::publication(&card.snapshot)?.unbounded(token, card.revision)?;
    let chart = surface.charts.get(index).ok_or(Refused::Unknown)?;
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
        let shared = runtime(registry, row.parent)
            .await
            .ok_or_else(|| Refused::Unavailable("discord client unavailable".into()))?;
        let taken = (press.card, press.request);
        let won =
            crate::services::chat::session_choice::app_answer(pool, &shared, owner, press).await?;
        return settled(pool, taken, won).await;
    }
    let mut surface = Surface::publication(&row.snapshot)?;
    let index = surface.index_of(press.component).ok_or(Refused::Invalid)?;
    let token = row.card_token.as_str();
    let modal = format!("a2m:{token}:{}:{index}", row.revision);
    let (origin, action) = match press.input {
        Input::Button => ("a2ui", surface.activate(index, None).ok()),
        Input::Choice { values } => {
            if serde_json::to_vec(&values)
                .map_err(|_| Refused::Invalid)?
                .len()
                > crate::services::chat::a2ui::CARD_BYTES
            {
                return Err(Refused::Invalid);
            }
            ("a2ui", surface.activate(index, Some(&values)).ok())
        }
        Input::Form { values } => {
            if serde_json::to_vec(&values)
                .map_err(|_| Refused::Invalid)?
                .len()
                > crate::services::chat::a2ui::CARD_BYTES
            {
                return Err(Refused::Invalid);
            }
            let form = form(&surface, token, row.revision, &modal)?;
            ("a2ui-modal", form.and_then(|form| fill(form, values)))
        }
    };
    let action = action.ok_or(Refused::Invalid)?;
    let channel = ChannelId::new(press.channel);
    let trigger = Trigger {
        id: "",
        channel,
        message: MessageId::new(row.card_message_id as u64),
        user: owner,
        interaction: None,
        automatic: None,
    };
    let card = Active {
        token,
        revision: row.revision,
        index,
        parent: row.parent as u64,
        late: late(
            row.created_at,
            auto::quoted(token, &surface, row.question.as_deref()),
        ),
        surface,
        request: Some(press.request),
    };
    let won = commit(pool, trigger, &row.provider, card, origin, action).await?;
    if won.is_some()
        && let Some(shared) = runtime(registry, row.parent).await
    {
        let (pool, token) = (pool.clone(), token.to_owned());
        let http = bot_http::bot(&shared.http);
        tokio::spawn(async move {
            if let Err(error) = resume(&pool, http.as_deref(), &token, &shared.http, |channel| {
                shared.delivery_ready(channel)
            })
            .await
            {
                tracing::warn!(%error, "app answer delivery deferred");
            }
        });
    }
    settled(pool, (token, press.request), won.is_some()).await
}

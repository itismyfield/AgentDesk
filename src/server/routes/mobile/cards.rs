use std::collections::HashMap;

use sha2::{Digest, Sha256};

use super::*;
use crate::db::chat_cards::app::AppCard;
use crate::services::chat::button_cards::app::{self, Input, Press, Refused as CardRefused};

#[derive(Serialize)]
struct CardView {
    card_id: String,
    mark: String,
    agent_id: String,
    provider: String,
    channel_id: String,
    parent_channel_id: String,
    message_id: String,
    kind: String,
    question: Option<String>,
    surface: serde_json::Value,
    original: Option<serde_json::Value>,
    revision: i64,
    state: String,
    refused: Option<String>,
    answered_by: Option<String>,
    answer: Option<String>,
    answerable_until: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
}

impl From<AppCard> for CardView {
    fn from(card: AppCard) -> Self {
        Self {
            card_id: card.card_token,
            mark: card.mark,
            agent_id: card.agent_id,
            provider: card.provider,
            channel_id: card.channel_id.to_string(),
            parent_channel_id: card.parent.to_string(),
            message_id: card.card_message_id.to_string(),
            kind: card.kind,
            question: card.question,
            surface: card.snapshot,
            original: card.original_snapshot,
            revision: card.revision,
            state: card.state,
            refused: card.refused,
            answered_by: card.answered_by,
            answer: card.answer,
            answerable_until: card.answerable_until,
            created_at: card.created_at,
        }
    }
}

fn refused(refused: CardRefused) -> AppError {
    let (status, code, reason, message) = match refused {
        CardRefused::Unknown => (
            StatusCode::NOT_FOUND,
            ErrorCode::NotFound,
            "card_not_found",
            "there is no such card for this app",
        ),
        CardRefused::Changed => (
            StatusCode::CONFLICT,
            ErrorCode::Policy,
            "card_changed",
            "the card changed; read it again",
        ),
        CardRefused::Ended => (
            StatusCode::CONFLICT,
            ErrorCode::Policy,
            "card_closed",
            "the card no longer takes an answer",
        ),
        CardRefused::Expired => (
            StatusCode::CONFLICT,
            ErrorCode::Policy,
            "card_expired",
            "the time to answer this card has passed",
        ),
        CardRefused::Invalid => {
            return invalid_request("the answer does not fit this part of the card");
        }
        CardRefused::Unavailable(error) => {
            tracing::warn!(%error, "app card request failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::Database,
                "cards_unavailable",
                "cards cannot be read right now",
            )
        }
    };
    refusal(status, code, reason, message)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Known {
    #[serde(default)]
    known: HashMap<String, String>,
}

pub(in crate::server::routes) async fn sync(
    State(mobile): State<Mobile>,
    request: Request,
) -> AppResult<Response> {
    let caller = caller(&mobile, request).await?;
    caller.device().await?;
    let asked: Known = serde_json::from_slice(&caller.body)
        .map_err(|_| invalid_request("the body does not match the card list request"))?;
    let (listed, cards, more) = app::sync(&caller.pool, &asked.known)
        .await
        .map_err(refused)?;
    let order: Vec<_> = listed.into_iter().map(|card| card.card_token).collect();
    let cards: Vec<_> = cards.into_iter().map(CardView::from).collect();
    Ok(Json(json!({"order": order, "cards": cards, "more": more})).into_response())
}

#[derive(Deserialize)]
struct Answer {
    channel_id: String,
    revision: i64,
    component_id: String,
    #[serde(flatten)]
    input: Input,
}

pub(in crate::server::routes) async fn press(
    State(mobile): State<Mobile>,
    Path(card): Path<String>,
    request: Request,
) -> AppResult<Response> {
    if !mobile.config.cards {
        return Err(refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Config,
            "cards_not_open",
            "answering cards from the app is turned off",
        ));
    }
    let caller = caller(&mobile, request).await?;
    let device = caller.device().await?;
    let unreadable = || invalid_request("the body does not match a card answer");
    let answer: Answer = serde_json::from_slice(&caller.body).map_err(|_| unreadable())?;
    let same = Sha256::new()
        .chain_update(device.device_id)
        .chain_update(&card)
        .chain_update(&caller.body);
    let request = format!("{:x}", same.finalize());
    let press = Press {
        card: &card,
        request: &request,
        channel: answer.channel_id.parse().map_err(|_| unreadable())?,
        revision: answer.revision,
        component: &answer.component_id,
        input: answer.input,
    };
    let card = app::press(
        &caller.pool,
        mobile.registry.as_deref(),
        caller.owner,
        press,
    )
    .await
    .map_err(refused)?;
    Ok(Json(json!({"card": CardView::from(card)})).into_response())
}

pub(in crate::server::routes) async fn asset(
    State(mobile): State<Mobile>,
    Path((card, index)): Path<(String, usize)>,
    request: Request,
) -> AppResult<Response> {
    let caller = caller(&mobile, request).await?;
    caller.empty_body()?;
    caller.device().await?;
    let png = app::chart(&caller.pool, &card, index)
        .await
        .map_err(refused)?;
    Ok(([(header::CONTENT_TYPE, "image/png")], png).into_response())
}

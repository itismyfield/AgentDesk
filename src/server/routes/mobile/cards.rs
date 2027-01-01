use std::collections::HashMap;

use sha2::{Digest, Sha256};

use super::*;
use crate::db::chat_cards::app::{AppCard, Cursor, LIST_LIMIT};
use crate::server::routes::respond::{cursor_position, next_cursor};
use crate::services::chat::cards::receipt::app;
use crate::services::chat::questions::{Input, Press, Refused as CardRefused};

fn view(card: AppCard) -> serde_json::Value {
    json!({
        "card_id": card.card_token, "mark": card.mark,
        "agent_id": card.agent_id, "provider": card.provider,
        "channel_id": card.channel_id.to_string(),
        "parent_channel_id": card.parent.to_string(),
        "message_id": card.card_message_id.to_string(),
        "kind": card.kind, "question": card.question,
        "surface": card.snapshot, "original": card.original_snapshot,
        "revision": card.revision, "state": card.state, "refused": card.refused,
        "answered_by": card.answered_by, "answer": card.answer,
        "answerable_until": card.answerable_until, "created_at": card.created_at,
        "after_turn_id": card.after_turn_id,
        "asks": card.asks, "ended_reason": card.ended_reason,
    })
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
        CardRefused::TooLong => {
            return invalid_request("the answer is too long to deliver; shorten it");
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
    after: Option<String>,
}

pub(in crate::server::routes) async fn sync(
    State(mobile): State<Mobile>,
    request: Request,
) -> AppResult<Response> {
    let caller = caller(&mobile, request).await?;
    caller.device().await?;
    let asked: Known = serde_json::from_slice(&caller.body)
        .map_err(|_| invalid_request("the body does not match the card list request"))?;
    let scope = json!("mobile-card-list");
    let after = cursor_position::<Cursor>(&scope, asked.after.as_deref())?;
    let (mut listed, cards, more) = app::sync(&caller.pool, &asked.known, after.as_ref())
        .await
        .map_err(refused)?;
    let next_after = next_cursor(&mut listed, LIST_LIMIT, &scope, |row| {
        json!([row.created_at, row.card_token])
    })
    .filter(|_| !more);
    let order: Vec<_> = listed.into_iter().map(|card| card.card_token).collect();
    let cards: Vec<_> = cards.into_iter().map(view).collect();
    Ok(
        Json(json!({"order": order, "cards": cards, "more": more, "next_after": next_after}))
            .into_response(),
    )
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
    let caller = caller_with_limit(&mobile, request, PRESS_BODY_LIMIT).await?;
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
    Ok(Json(json!({"card": view(card)})).into_response())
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

use super::super::{decision_forums, http};
use crate::domain::ids::{ChannelId, MessageId};
use axum::http::StatusCode as Code;
use poise::serenity_prelude::{self as serenity, Http};
use serde_json::Value;
use sqlx::PgPool;

type Refusal = (Code, &'static str);

fn discord_error(error: serenity::Error) -> Refusal {
    match decision_forums::status(&error) {
        Some(404) => (Code::NOT_FOUND, "message_not_found"),
        Some(403) => (Code::FORBIDDEN, "bot_permission_denied"),
        _ => (Code::BAD_GATEWAY, "discord_unavailable"),
    }
}

fn awaiting_input(value: &Value, stored: Option<&str>) -> bool {
    let live = |id: &str| stored.is_none() || id.split(':').nth(1) != stored;
    match value {
        Value::Array(values) => values.iter().any(|value| awaiting_input(value, stored)),
        Value::Object(fields) => {
            (value["custom_id"].as_str().is_some_and(live) && value["disabled"] != true)
                || fields.values().any(|value| awaiting_input(value, stored))
        }
        _ => false,
    }
}

pub(super) async fn delete_verified(
    bot: &Http,
    pool: &PgPool,
    channel: ChannelId,
    message: MessageId,
) -> Result<(), Refusal> {
    let value = http::channel_message_value(bot, channel, message)
        .await
        .map_err(discord_error)?;
    let message_id = message.to_string();
    if value["id"] != message_id || value["channel_id"] != channel.to_string() {
        return Err((Code::FORBIDDEN, "message_scope_mismatch"));
    }
    if value["author"]["bot"] != true {
        return Err((Code::FORBIDDEN, "human_message"));
    }
    let me = adk_runtime::services::discord_http::admitted(bot.get_current_user())
        .await
        .map_err(discord_error)?;
    if !value["webhook_id"].is_null() || value["author"]["id"] != me.id.to_string() {
        return Err((Code::FORBIDDEN, "other_bot_message"));
    }
    let rows = sqlx::query_as::<_, (bool, Option<String>, Option<i64>)>(
        "SELECT EXISTS(SELECT FROM decision_requests r JOIN decision_publications p USING(request_id)
                       WHERE r.closed_at IS NULL AND (p.forum_message_id=$1 OR p.dm_message_id=$1))
             OR COALESCE(c.status='active' AND c.kind IS DISTINCT FROM 'view'
                         AND (c.delivery_state IN ('pending','unknown') OR c.expires_at>NOW()
                         AND (c.answerable_until IS NULL OR c.answerable_until>NOW())),FALSE),
                CASE WHEN c.kind IS NOT NULL THEN c.card_token END, c.channel_id
         FROM (SELECT) one LEFT JOIN discord_chat_cards c
              ON c.card_message_id=$2 OR c.fragment_message_ids @> ARRAY[$2::bigint]"
    ).bind(message_id).bind(message.get() as i64)
        .fetch_all(pool).await.map_err(|_| (Code::SERVICE_UNAVAILABLE, "card_state_unavailable"))?;
    let [(open, stored, scope)] = rows.as_slice() else {
        return Err((Code::SERVICE_UNAVAILABLE, "card_state_unavailable"));
    };
    if scope.is_some_and(|id| id != channel.get() as i64) {
        return Err((Code::FORBIDDEN, "message_scope_mismatch"));
    }
    if *open || awaiting_input(&value["components"], stored.as_deref()) {
        return Err((Code::CONFLICT, "awaiting_input"));
    }
    http::delete_channel_message(bot, channel, message)
        .await
        .map_err(discord_error)
}

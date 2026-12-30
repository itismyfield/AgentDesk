use super::super::{decision_forums, http, status::HealthRegistry};
use super::{Code, Http, MessageId, PgPool, Value, binding, bot_http, session_runtime, turn_io};
use crate::domain::ids::ChannelId;
use poise::serenity_prelude as serenity;

type Refusal = (Code, &'static str);

fn discord_error(error: serenity::Error) -> Refusal {
    match decision_forums::status(&error) {
        Some(404) => (Code::NOT_FOUND, "message_not_found"),
        Some(403) => (Code::FORBIDDEN, "bot_permission_denied"),
        _ => (Code::BAD_GATEWAY, "discord_unavailable"),
    }
}

fn awaiting_input(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().any(awaiting_input),
        Value::Object(fields) => {
            (value["custom_id"].is_string() && value["disabled"] != true)
                || fields.values().any(awaiting_input)
        }
        _ => false,
    }
}

pub async fn delete_owned_message(
    registry: &HealthRegistry,
    pool: &PgPool,
    agent: &str,
    parent: ChannelId,
    channel: ChannelId,
    message: MessageId,
) -> Result<(), Refusal> {
    let denied = (Code::FORBIDDEN, "channel_not_owned");
    let (_, provider) = binding(parent)
        .filter(|(owner, _)| owner == agent)
        .ok_or(denied)?;
    let http = registry
        .shared_for_provider_on_channel(&provider, parent)
        .await
        .and_then(|s| bot_http::bot(&s.http))
        .ok_or((Code::SERVICE_UNAVAILABLE, "bot_unavailable"))?;
    if channel != parent
        && (binding(channel).is_some()
            || session_runtime::checked_thread_parent(&turn_io(&http), channel)
                .await
                .map_err(|_| (Code::FORBIDDEN, "thread_parent_unverified"))?
                != Some(parent))
    {
        return Err(denied);
    }
    delete_verified(&http, pool, channel, message).await
}

async fn delete_verified(
    bot: &Http,
    pool: &PgPool,
    channel: ChannelId,
    message: MessageId,
) -> Result<(), Refusal> {
    let value = http::channel_message_value(bot, channel, message)
        .await
        .map_err(discord_error)?;
    if value["id"] != message.get().to_string() || value["channel_id"] != channel.get().to_string()
    {
        return Err((Code::FORBIDDEN, "message_scope_mismatch"));
    }
    if value["author"]["bot"] != true {
        return Err((Code::FORBIDDEN, "human_message"));
    }
    let me = adk_runtime::services::discord_http::admitted(bot.get_current_user())
        .await
        .map_err(discord_error)?;
    if !value["webhook_id"].is_null() || value["author"]["id"] != me.id.get().to_string() {
        return Err((Code::FORBIDDEN, "other_bot_message"));
    }
    if awaiting_input(&value["components"]) || sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM decision_requests r JOIN decision_publications p USING(request_id)
                       WHERE r.closed_at IS NULL AND p.forum_message_id=$1)
             OR EXISTS(SELECT FROM discord_chat_cards
                       WHERE card_message_id=$2 AND status='active' AND expires_at>NOW())"
    ).bind(message.get().to_string()).bind(message.get() as i64)
        .fetch_one(pool).await.map_err(|_| (Code::SERVICE_UNAVAILABLE, "card_state_unavailable"))? {
        return Err((Code::CONFLICT, "awaiting_input"));
    }
    http::delete_channel_message(bot, channel, message)
        .await
        .map_err(discord_error)
}

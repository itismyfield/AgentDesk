use super::super::{Error, check_auth, formatting::Context};
use super::autocomplete;
use super::stop::FORWARD_FAILED;
use super::waiting_owner::{WaitingCall, ask, cancel_waiting, owner_inputs, unreachable_reply};
use crate::domain::ids::MessageId;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::queue::waiting_inputs::list_waiting_inputs;
use crate::services::chat::session_notice::public_input;
use axum::http::StatusCode;
use poise::serenity_prelude::{CreateAutocompleteResponse, UserId};

pub(crate) fn parse_queued_message_id(raw: &str) -> Option<MessageId> {
    let raw = raw.trim();
    let id = if let Some(path) = raw.strip_prefix("https://discord.com/channels/") {
        let [guild, channel, message]: [&str; 3] =
            path.split('/').collect::<Vec<_>>().try_into().ok()?;
        if guild != "@me" {
            guild.parse::<std::num::NonZeroU64>().ok()?;
        }
        channel.parse::<std::num::NonZeroU64>().ok()?;
        message
    } else {
        raw
    };
    id.parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .map(MessageId::new)
}

#[doc = "지정한 대기 중인 글을 취소합니다. 번호를 비우면 기다리는 글만 모두 취소합니다"]
#[poise::command(slash_command, rename = "cancel-queued")]
pub(crate) async fn cmd_cancel_queued(
    ctx: Context<'_>,
    #[description = "대기 중인 글 또는 원문 링크 · 생략하면 모두 취소"]
    #[autocomplete = "autocomplete_cancel_queued"]
    message_id: Option<String>,
) -> Result<(), Error> {
    if !check_auth(
        ids::user_id(ctx.author().id),
        &ctx.author().name,
        &ctx.data().shared,
        &ctx.data().token,
    )
    .await
    {
        return Ok(());
    }
    ctx.defer().await?;
    let target = message_id.as_deref().map(parse_queued_message_id);
    if matches!(target, Some(None)) {
        text_reply::say(ctx, "목록에서 글을 고르거나 원문 링크를 붙여 넣어 주세요.").await?;
        return Ok(());
    }
    let at = (ctx.id(), ids::channel_id(ctx.channel_id()));
    let reply = cancel_waiting(ctx.data(), at, target.flatten()).await;
    crate::services::chat::formatting::send_long_message_ctx(ctx, &reply).await
}

const OWNER_UNREACHABLE: &str = "owner-unreachable";
const ANSWER_MARGIN: std::time::Duration = std::time::Duration::from_millis(300);

pub(super) async fn autocomplete_cancel_queued(
    ctx: Context<'_>,
    partial: &str,
) -> CreateAutocompleteResponse {
    if !autocomplete::authorized(ctx).await {
        return CreateAutocompleteResponse::new();
    }
    autocomplete::complete(ctx, partial, async {
        let unknown = |text: &str| vec![(text.to_owned(), OWNER_UNREACHABLE.to_owned())];
        let at = (ctx.id(), ids::channel_id(ctx.channel_id()));
        let deadline = autocomplete::query_deadline(ctx).await - ANSWER_MARGIN;
        let asked = tokio::time::timeout_at(deadline.into(), ask(ctx.data(), at, WaitingCall::List)).await;
        let inputs = match asked {
            Err(_) => return unknown(FORWARD_FAILED),
            Ok(Ok(Some((StatusCode::OK, body)))) => owner_inputs(&body["inputs"]),
            Ok(Ok(Some((status, body)))) => {
                tracing::warn!(%status, reason = ?body["code"], "cancel autocomplete owner unavailable");
                return unknown(unreachable_reply(&body));
            }
            Ok(owner) => {
                let inputs = match ctx.data().shared.mailbox_peek(at.1) {
                    Some(mailbox) => list_waiting_inputs(&mailbox).await,
                    None => Ok(Vec::new()),
                };
                match inputs {
                    Ok(inputs) if inputs.is_empty() && owner.is_err() => {
                        return unknown(FORWARD_FAILED);
                    }
                    Ok(inputs) => inputs,
                    Err(error) => {
                        tracing::warn!(%error, "cancel autocomplete waiting inputs unavailable");
                        return Vec::new();
                    }
                }
            }
        };
        inputs
            .into_iter()
            .map(|item| {
                let (author, id, at) = (item.author_id, item.message_id, item.queued_at_ms);
                let label = label(ctx, author, id, at, &item.text, item.retained());
                (label, id.to_string())
            })
            .collect()
    })
    .await
}

fn label(
    ctx: Context<'_>,
    author: u64,
    id: u64,
    at: Option<u64>,
    text: &str,
    retained: bool,
) -> String {
    let text = public_input(text);
    let author = if author <= 1 {
        "자동 요청".into()
    } else {
        ctx.serenity_context()
            .cache
            .user(UserId::new(author))
            .map(|user| user.display_name().to_owned())
            .unwrap_or_else(|| "작성자 확인 불가".into())
    };
    let at = at
        .and_then(|at| i64::try_from(at).ok())
        .and_then(chrono::DateTime::from_timestamp_millis)
        .unwrap_or_else(|| MessageId::new(id).created_at());
    let time = at
        .with_timezone(&chrono_tz::Asia::Seoul)
        .format("%m-%d %H:%M");
    format!(
        "{author} · {time} · {}{text}",
        if retained { "(보관) " } else { "" }
    )
}

#[cfg(test)]
mod soft_clear_notify_tests {
    use super::parse_queued_message_id;
    use crate::domain::ids::MessageId;

    #[test]
    fn queued_cancel_parser_accepts_exact_nonzero_ids_only() {
        assert_eq!(parse_queued_message_id(" 42 "), Some(MessageId::new(42)));
        assert_eq!(parse_queued_message_id("0"), None);
        assert_eq!(parse_queued_message_id("stale"), None);
    }
}

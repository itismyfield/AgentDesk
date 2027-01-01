use super::super::{Error, check_auth, formatting::Context};
use super::autocomplete;
use super::stop::{FORWARD_FAILED, OFFLINE, UPGRADE};
use super::waiting_owner::{WaitingCall, ask_owner};
use crate::domain::ids::MessageId;
use crate::services::chat::formatting::text_reply;
use crate::services::chat::ids;
use crate::services::chat::queue::waiting_inputs::{WaitingInput, list_waiting_inputs};
use crate::services::chat::queue::{
    CancelAllReport, CancelledInput, mailbox_cancel_all_waiting,
    mailbox_cancel_queued_primary_message,
};
use crate::services::chat::session_notice::public_input;
use crate::services::session_forwarding::ForwardCallerContext;
use axum::http::{HeaderMap, StatusCode};
use poise::serenity_prelude::{CreateAutocompleteResponse, UserId};
use serde_json::Value;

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
    let Some(raw) = message_id else {
        let owner = ask(ctx, WaitingCall::Cancel(None)).await;
        if let Ok(Some((_, body))) = &owner {
            let reply = match body["outcome"].as_str() {
                Some(_) => clear_reply(&owner_report(body)),
                None => unreachable_reply(body).to_owned(),
            };
            return crate::services::chat::formatting::send_long_message_ctx(ctx, &reply).await;
        }
        let report = mailbox_cancel_all_waiting(
            &ctx.data().shared,
            &ctx.data().provider,
            ids::channel_id(ctx.channel_id()),
        )
        .await;
        let nothing = report.error.is_none()
            && report.queued.is_empty()
            && report.retained.is_empty()
            && !report.continuation_cancelled;
        let reply = if owner.is_err() && nothing {
            FORWARD_FAILED.to_owned()
        } else {
            clear_reply(&report)
        };
        return crate::services::chat::formatting::send_long_message_ctx(ctx, &reply).await;
    };
    let Some(message_id) = parse_queued_message_id(&raw) else {
        text_reply::say(ctx, "목록에서 글을 고르거나 원문 링크를 붙여 넣어 주세요.").await?;
        return Ok(());
    };
    let owner = ask(ctx, WaitingCall::Cancel(Some(message_id))).await;
    if let Ok(Some((_, body))) = &owner {
        let reply = match (body["outcome"].as_str(), body["error"].as_str()) {
            (None, _) => unreachable_reply(body).to_owned(),
            (_, Some(error)) => unconfirmed_reply(error),
            (Some("cancelled"), _) => CANCELLED.to_owned(),
            _ => NOT_WAITING.to_owned(),
        };
        text_reply::say(ctx, reply).await?;
        return Ok(());
    }
    let result = mailbox_cancel_queued_primary_message(
        &ctx.data().shared,
        &ctx.data().provider,
        ids::channel_id(ctx.channel_id()),
        message_id,
    )
    .await;
    if let Some(refused) = result.refused {
        text_reply::say(ctx, refused).await?;
    } else if let Some(error) = result.persistence_error {
        text_reply::say(ctx, unconfirmed_reply(&error)).await?;
    } else if result.removed.is_some() {
        text_reply::say(ctx, CANCELLED).await?;
    } else if owner.is_err() {
        text_reply::say(ctx, FORWARD_FAILED).await?;
    } else {
        text_reply::say(ctx, NOT_WAITING).await?;
    }
    Ok(())
}

const OWNER_UNREACHABLE: &str = "owner-unreachable";
const ANSWER_MARGIN: std::time::Duration = std::time::Duration::from_millis(300);
const CANCELLED: &str = "대기 중인 글을 취소했어요.";
const NOT_WAITING: &str = "이미 처리했거나 현재 채널의 대기열에 없는 글이에요.";

async fn ask(ctx: Context<'_>, call: WaitingCall) -> Result<Option<(StatusCode, Value)>, String> {
    let forward = ForwardCallerContext::from_live_globals(ctx.data().shared.pg_pool.clone());
    let channel = ids::channel_id(ctx.channel_id());
    let provider = ctx.data().provider.as_str();
    ask_owner(&forward, &HeaderMap::new(), channel, provider, call)
        .await
        .inspect_err(|error| tracing::warn!(%channel, %error, "waiting input owner lookup failed"))
}

fn unreachable_reply(body: &Value) -> &'static str {
    match body["code"].as_str() {
        Some("worker_node_stale" | "worker_node_missing") => OFFLINE,
        Some(
            "worker_api_base_url_missing"
            | "trusted_forward_origin_missing"
            | "session_forwarding_capability_missing",
        ) => UPGRADE,
        _ => FORWARD_FAILED,
    }
}

fn unconfirmed_reply(error: &str) -> String {
    format!(
        "취소 결과를 저장했는지 확인하지 못했어요. {}",
        text_reply::command_reason(error)
    )
}

fn owner_inputs(list: &Value) -> Vec<WaitingInput> {
    let items = list.as_array().into_iter().flatten();
    items.filter_map(WaitingInput::from_wire).collect()
}

fn owner_report(body: &Value) -> CancelAllReport {
    let count = |key: &str| body[key].as_u64().unwrap_or_default() as usize;
    let (retained, queued): (Vec<_>, Vec<_>) = owner_inputs(&body["removed"])
        .into_iter()
        .partition(WaitingInput::retained);
    let input = |item: WaitingInput| CancelledInput {
        author: item.author_id,
        id: item.message_id,
        text: item.text,
    };
    CancelAllReport {
        queued: queued.into_iter().map(input).collect(),
        retained: retained.into_iter().map(input).collect(),
        uncertain: count("uncertain"),
        kept: count("kept"),
        error: body["error"].as_str().map(str::to_owned),
        ..Default::default()
    }
}

pub(super) async fn autocomplete_cancel_queued(
    ctx: Context<'_>,
    partial: &str,
) -> CreateAutocompleteResponse {
    if !autocomplete::authorized(ctx).await {
        return CreateAutocompleteResponse::new();
    }
    autocomplete::complete(ctx, partial, async {
        let unknown = |text: &str| vec![(text.to_owned(), OWNER_UNREACHABLE.to_owned())];
        let deadline = autocomplete::query_deadline(ctx).await - ANSWER_MARGIN;
        let asked = tokio::time::timeout_at(deadline.into(), ask(ctx, WaitingCall::List)).await;
        let inputs = match asked {
            Err(_) => return unknown(FORWARD_FAILED),
            Ok(Ok(Some((StatusCode::OK, body)))) => owner_inputs(&body["inputs"]),
            Ok(Ok(Some((status, body)))) => {
                tracing::warn!(%status, reason = ?body["code"], "cancel autocomplete owner unavailable");
                return unknown(unreachable_reply(&body));
            }
            Ok(owner) => {
                let channel = ids::channel_id(ctx.channel_id());
                let inputs = match ctx.data().shared.mailbox_peek(channel) {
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

pub(super) fn clear_reply(report: &CancelAllReport) -> String {
    if report.error.is_some() || report.count_unknown {
        let reason = report
            .error
            .as_deref()
            .unwrap_or("대기 중인 글 수를 확인하지 못했어요.");
        let reason = text_reply::command_reason(reason);
        return format!(
            "대기열 비우기 저장을 확인하지 못했어요. 재시작 후 글이 복원될 수 있어요. {reason}"
        );
    }
    let queued = report.queued.len();
    let retained = report.retained.len();
    let total = queued + retained;
    let mut lines = vec![format!(
        "대기 중인 글 {queued}개와 보관 {retained}개, 총 {total}개를 비웠어요(전달 직전 포함)."
    )];
    lines.extend(report.queued.iter().chain(&report.retained).map(excerpt));
    let uncertain = report.uncertain;
    if uncertain > 0 {
        lines.push(format!(
            "보관 {uncertain}개는 전송 여부가 불확정이어서 기록과 늦은 전달 확인을 보존했어요."
        ));
    }
    let kept = report.kept;
    if kept > 0 {
        lines.push(format!(
            "유지 {kept}개 · 진행 중인 글은 계속 처리해요. 평소처럼 결과를 알릴 수 있어요."
        ));
    }
    lines.join("\n")
}

fn excerpt(item: &CancelledInput) -> String {
    let text: String = public_input(&item.text)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(100)
        .collect();
    format!("• {text}")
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

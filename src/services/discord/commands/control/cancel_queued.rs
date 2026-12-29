use super::super::super::{Error, check_auth, formatting::Context};
use super::super::autocomplete;
use crate::domain::ids::MessageId;
use crate::services::discord::formatting::text_reply;
use crate::services::discord::id_bridge;
use crate::services::discord::queue_io::waiting_inputs::list_waiting_inputs;
use crate::services::discord::queue_io::{
    CancelAllReport, CancelledInput, mailbox_cancel_all_waiting,
    mailbox_cancel_queued_primary_message,
};
use crate::services::discord::session_notice::public_input;
use poise::serenity_prelude::{CreateAutocompleteResponse, UserId};

pub(in crate::services::discord::commands) fn parse_queued_message_id(
    raw: &str,
) -> Option<MessageId> {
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

#[doc = "지정한 대기 글을 취소합니다. 번호를 비우면 기다리는 글만 모두 취소합니다"]
#[poise::command(slash_command, rename = "cancel-queued")]
pub(in crate::services::discord) async fn cmd_cancel_queued(
    ctx: Context<'_>,
    #[description = "대기 중인 글 또는 원문 링크 · 생략하면 모두 취소"]
    #[autocomplete = "autocomplete_cancel_queued"]
    message_id: Option<String>,
) -> Result<(), Error> {
    if !check_auth(
        id_bridge::user_id(ctx.author().id),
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
        let report = mailbox_cancel_all_waiting(
            &ctx.data().shared,
            &ctx.data().provider,
            id_bridge::channel_id(ctx.channel_id()),
        )
        .await;
        return crate::services::discord::formatting::send_long_message_ctx(
            ctx,
            &clear_reply(&report),
        )
        .await;
    };
    let Some(message_id) = parse_queued_message_id(&raw) else {
        text_reply::say(ctx, "목록에서 글을 고르거나 원문 링크를 붙여 넣어 주세요.").await?;
        return Ok(());
    };
    let result = mailbox_cancel_queued_primary_message(
        &ctx.data().shared,
        &ctx.data().provider,
        id_bridge::channel_id(ctx.channel_id()),
        message_id,
    )
    .await;
    if let Some(error) = result.persistence_error {
        text_reply::say(
            ctx,
            format!(
                "취소 결과를 저장했는지 확인하지 못했어요. {}",
                text_reply::command_reason(error)
            ),
        )
        .await?;
    } else if result.removed.is_some() {
        text_reply::say(ctx, "대기 중인 글을 취소했어요.").await?;
    } else {
        text_reply::say(ctx, "이미 처리했거나 현재 채널의 대기열에 없는 글이에요.").await?;
    }
    Ok(())
}

pub(super) async fn autocomplete_cancel_queued(
    ctx: Context<'_>,
    partial: &str,
) -> CreateAutocompleteResponse {
    if !autocomplete::authorized(ctx).await {
        return CreateAutocompleteResponse::new();
    }
    autocomplete::complete(ctx, partial, async {
        let Some(mailbox) = ctx
            .data()
            .shared
            .mailbox_peek(id_bridge::channel_id(ctx.channel_id()))
        else {
            return Vec::new();
        };
        let inputs = match list_waiting_inputs(&mailbox).await {
            Ok(inputs) => inputs,
            Err(error) => {
                tracing::warn!(%error, "cancel autocomplete waiting inputs unavailable");
                return Vec::new();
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
        return format!(
            "대기열 비우기의 저장 완료를 확인하지 못했어요. 재시작 후 입력이 복원될 수 있어요. {}",
            text_reply::command_reason(
                report
                    .error
                    .as_deref()
                    .unwrap_or("대기 글 수를 확인하지 못했어요.")
            )
        );
    }
    let mut lines = vec![format!(
        "대기 {}개와 보관 {}개, 총 {}개를 비웠어요(전달 직전 포함).",
        report.queued.len(),
        report.retained.len(),
        report.queued.len() + report.retained.len()
    )];
    for item in report.queued.iter().chain(&report.retained) {
        lines.push(excerpt(item));
    }
    if report.uncertain > 0 {
        lines.push(format!(
            "보관 {}개는 전송 여부가 불확정이어서 기록과 늦은 전달 확인을 보존했어요.",
            report.uncertain
        ));
    }
    if report.kept > 0 {
        lines.push(format!(
            "유지 {}개: 진행 중인 입력은 그대로 진행합니다(결과는 평소처럼 안내될 수 있음).",
            report.kept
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

use crate::services::discord::formatting::text_reply;
use crate::services::discord::id_bridge;

use poise::CreateReply;

use super::super::{Error, check_auth, formatting::Context};
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::tui_o::store::tool_card_switch::{
    self, Level, Published, ToolCardSwitch as Display,
};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub(in crate::services::discord) enum ToolCallAction {
    #[name = "detail"]
    Detail,
    #[name = "minimal"]
    Minimal,
    #[name = "off"]
    Off,
    #[name = "status"]
    Status,
}

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub(in crate::services::discord) enum ThinkingAction {
    #[name = "on"]
    On,
    #[name = "off"]
    Off,
    #[name = "status"]
    Status,
}

fn level_label(level: Level) -> &'static str {
    match level {
        Level::Detail => "detail",
        Level::Minimal => "minimal",
        Level::Off => "off",
    }
}

fn status_text(
    label: &str,
    global: bool,
    value: &tool_card_switch::Value,
    kind: ProviderKind,
) -> String {
    let level = tool_card_switch::effective(global, value);
    let status = match (label, level) {
        ("생각 줄", Level::Off) => "끔",
        ("생각 줄", _) => "켬",
        _ => level_label(level),
    };
    let basis = if !global {
        "설정 전체 차단"
    } else {
        match value {
            Ok(Some(_)) => "채널 설정",
            Ok(None) => "기본값",
            Err(_) => "설정 파일 오류",
        }
    };
    let provider = kind.display_name();
    let mut text = format!("{label}: {} · 근거: {basis} · 채널: {provider}", status);
    if let Ok(Some(value)) = value {
        text.push_str(&format!(
            "\n마지막 변경: <@{}> · {}",
            value.by,
            value.at.to_rfc3339()
        ));
    }
    text
}

fn provider(ctx: Context<'_>) -> Option<ProviderKind> {
    crate::services::tui_o::cutover::with_boot_channels(|boot| {
        let boot = boot?;
        let channel = ctx.channel_id().get();
        #[cfg(unix)]
        if crate::services::agy_acp::plan::allows_input(
            crate::services::agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed),
            &ctx.data().provider,
        ) && let Some(target) = boot.agy_target(channel)
            && crate::services::turn_host::recorded_seat(channel, target.logical_channel())
                .is_some()
        {
            return Some(ProviderKind::Antigravity);
        }
        match boot.kind(channel)? {
            RuntimeHandoffKind::ClaudeTui => Some(ProviderKind::Claude),
            RuntimeHandoffKind::CodexTui => Some(ProviderKind::Codex),
            _ => None,
        }
    })
}

async fn run(ctx: Context<'_>, display: Display, enabled: Option<Level>) -> Result<(), Error> {
    let author = ctx.author();
    if !check_auth(
        id_bridge::user_id(author.id),
        &author.name,
        &ctx.data().shared,
        &ctx.data().token,
    )
    .await
    {
        return Ok(());
    }
    log_command_received!(
        ctx.channel_id().get(),
        &author.name,
        format_args!("/{}", ctx.command().name)
    );
    let content = response(ctx, display, enabled);
    text_reply::send(
        ctx,
        CreateReply::default()
            .content(content)
            .ephemeral(enabled.is_none()),
    )
    .await?;
    Ok(())
}

fn response(ctx: Context<'_>, display: Display, enabled: Option<Level>) -> String {
    let label = match display {
        Display::Tool => "도구 카드",
        Display::Thinking => "생각 줄",
    };
    let Some(kind) = provider(ctx).filter(ProviderKind::is_supported) else {
        return match display {
            Display::Tool => "이 채널은 O 출력 채널이 아니라 도구 카드가 나오지 않아요",
            Display::Thinking => "이 채널은 O 출력 채널이 아니라 생각 줄이 나오지 않아요",
        }
        .into();
    };
    if display == Display::Thinking
        && let Err(reason) = kind.session_feature(|f| f.thinking)
    {
        return reason.to_string();
    }
    let Some(root) = crate::config::runtime_root() else {
        return format!("{label} 설정 저장 위치를 확인하지 못했어요");
    };
    let channel = ctx.channel_id().get();
    let Some(enabled) = enabled else {
        return status_text(
            label,
            display.global_enabled(),
            &display.status(&root, channel),
            kind,
        );
    };
    let published = match display.set(&root, channel, enabled, ctx.author().id.get()) {
        Ok(published) => published,
        Err(error) => {
            tracing::warn!(channel_id = channel, %error, "tool card preference not published");
            return format!("{label} 설정을 저장하지 못했어요. 설정은 바뀌지 않았어요");
        }
    };
    let mut text = match (display, enabled) {
        (Display::Tool, level) => format!(
            "도구 카드: {}. 지금 진행 중인 묶음은 그대로 마무리하고 다음 묶음부터 적용돼요",
            level_label(level)
        ),
        (Display::Thinking, Level::Off) => "생각 줄: 끔. 새 생각 줄은 표시하지 않아요".into(),
        (Display::Thinking, _) => "생각 줄: 켬. 완성된 생각 줄만 표시해요".into(),
    };
    if !display.global_enabled() {
        text.push_str("\n설정 전체 차단이 켜져 있어 현재 실효값은 끔이에요");
    }
    if let Published::PublishedUnsynced(error) = published {
        tracing::warn!(channel_id = channel, %error, "tool card preference published without directory sync");
        text.push_str("\n현재 설정은 적용됐지만 디스크 동기화에 실패해 호스트 장애 뒤에는 유지되지 않을 수 있어요");
    }
    text
}

#[doc = "/tool-call detail|minimal|off|status — 도구 카드 수준 설정·조회. minimal은 REPL 내부 줄을 숨기고 같은 묶음 안의 개수만 표시합니다"]
#[poise::command(slash_command, rename = "tool-call")]
pub(in crate::services::discord) async fn cmd_tool_call(
    ctx: Context<'_>,
    #[description = "상세(detail), 간단히(minimal), 숨기기(off), 설정 확인(status)"]
    action: ToolCallAction,
) -> Result<(), Error> {
    let level = match action {
        ToolCallAction::Detail => Some(Level::Detail),
        ToolCallAction::Minimal => Some(Level::Minimal),
        ToolCallAction::Off => Some(Level::Off),
        ToolCallAction::Status => None,
    };
    run(ctx, Display::Tool, level).await
}

#[poise::command(slash_command, rename = "thinking")]
pub(in crate::services::discord) async fn cmd_thinking(
    ctx: Context<'_>,
    #[description = "표시(on), 숨기기(off), 설정 확인(status)"] action: ThinkingAction,
) -> Result<(), Error> {
    let level = match action {
        ThinkingAction::On => Some(Level::Detail),
        ThinkingAction::Off => Some(Level::Off),
        ThinkingAction::Status => None,
    };
    run(ctx, Display::Thinking, level).await
}

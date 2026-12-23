use crate::services::discord::text_reply;
use std::path::PathBuf;

use poise::CreateReply;

use super::super::{Context, Error, check_auth};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::store::tool_card_switch::{self, Published, ToolCardSwitch as Display};

#[derive(Debug, Clone, Copy, poise::ChoiceParameter)]
pub(in crate::services::discord) enum ToolCallAction {
    #[name = "on"]
    On,
    #[name = "off"]
    Off,
    #[name = "status"]
    Status,
}

impl ToolCallAction {
    fn enabled(self) -> Option<bool> {
        match self {
            Self::On => Some(true),
            Self::Off => Some(false),
            Self::Status => None,
        }
    }
}

trait CommandContext: Sync {
    fn authorized(&self) -> impl std::future::Future<Output = bool> + Send;
    fn channel(&self) -> u64;
    fn user(&self) -> u64;
    fn kind(&self) -> Option<ProviderKind>;
    fn root(&self) -> Option<PathBuf>;
    fn global_enabled(&self, display: Display) -> bool;
    fn reply(
        &self,
        content: String,
        ephemeral: bool,
    ) -> impl std::future::Future<Output = Result<(), Error>> + Send;
}

fn status_text(
    label: &str,
    global: bool,
    value: &tool_card_switch::Value,
    kind: ProviderKind,
) -> String {
    let enabled = tool_card_switch::effective(global, value);
    let basis = if !global {
        "설정 전체 차단"
    } else {
        match value {
            Ok(Some(_)) => "채널 설정",
            Ok(None) => "기본값",
            Err(_) => "설정 파일 오류",
        }
    };
    let provider = match kind {
        ProviderKind::Claude => "Claude",
        ProviderKind::Codex => "Codex",
        ProviderKind::Antigravity => "Antigravity",
        _ => "기타",
    };
    let mut text = format!(
        "{label}: {} · 근거: {basis} · 채널: {provider}",
        if enabled { "켬" } else { "끔" }
    );
    if let Ok(Some(value)) = value {
        text.push_str(&format!(
            "\n마지막 변경: <@{}> · {}",
            value.by,
            value.at.to_rfc3339()
        ));
    }
    text
}

async fn run(
    ctx: &impl CommandContext,
    display: Display,
    action: ToolCallAction,
) -> Result<(), Error> {
    if !ctx.authorized().await {
        return Ok(());
    }
    let enabled = action.enabled();
    let label = match display {
        Display::Tool => "도구 카드",
        Display::Thinking => "생각 줄",
    };
    let Some(kind) = ctx.kind().filter(|kind| match display {
        Display::Tool => kind.is_supported(),
        Display::Thinking => *kind == ProviderKind::Antigravity,
    }) else {
        return ctx
            .reply(
                match display {
                    Display::Tool => "이 채널은 O 출력 채널이 아니라 도구 카드가 나오지 않아요",
                    Display::Thinking => "생각 줄은 Antigravity ACP 채널에서만 설정할 수 있어요",
                }
                .into(),
                enabled.is_none(),
            )
            .await;
    };
    let Some(root) = ctx.root() else {
        return ctx
            .reply(
                format!("{label} 설정 저장 위치를 확인하지 못했어요"),
                enabled.is_none(),
            )
            .await;
    };
    let Some(enabled) = enabled else {
        return ctx
            .reply(
                status_text(
                    label,
                    ctx.global_enabled(display),
                    &display.status(&root, ctx.channel()),
                    kind,
                ),
                true,
            )
            .await;
    };
    let published = match display.set(&root, ctx.channel(), enabled, ctx.user()) {
        Ok(published) => published,
        Err(error) => {
            tracing::warn!(channel_id = ctx.channel(), %error, "tool card preference not published");
            return ctx
                .reply(
                    format!("{label} 설정을 저장하지 못했어요. 설정은 바뀌지 않았어요"),
                    false,
                )
                .await;
        }
    };
    let mut text = match (display, enabled) {
        (Display::Tool, true) => "도구 카드: 켬. 다음 도구 묶음부터 적용돼요",
        (Display::Tool, false) => "도구 카드: 끔. 지금 진행 중인 묶음은 카드로 마무리된 뒤 꺼져요",
        (Display::Thinking, true) => "생각 줄: 켬. 완성된 생각 줄만 표시해요",
        (Display::Thinking, false) => "생각 줄: 끔. 새 생각 줄은 표시하지 않아요",
    }
    .to_owned();
    if !ctx.global_enabled(display) {
        text.push_str("\n설정 전체 차단이 켜져 있어 현재 실효값은 끔이에요");
    }
    if let Published::PublishedUnsynced(error) = published {
        tracing::warn!(channel_id = ctx.channel(), %error, "tool card preference published without directory sync");
        text.push_str("\n현재 설정은 적용됐지만 디스크 동기화에 실패해 호스트 장애 뒤에는 유지되지 않을 수 있어요");
    }
    ctx.reply(text, false).await
}

struct DiscordContext<'a>(Context<'a>);

impl CommandContext for DiscordContext<'_> {
    async fn authorized(&self) -> bool {
        let ctx = self.0;
        let allowed = check_auth(
            ctx.author().id,
            &ctx.author().name,
            &ctx.data().shared,
            &ctx.data().token,
        )
        .await;
        if allowed {
            log_command_received!(
                ctx.channel_id().get(),
                &ctx.author().name,
                format_args!("/{}", ctx.command().name)
            );
        }
        allowed
    }
    fn channel(&self) -> u64 {
        self.0.channel_id().get()
    }
    fn user(&self) -> u64 {
        self.0.author().id.get()
    }
    fn kind(&self) -> Option<ProviderKind> {
        let boot = crate::services::tui_o::channel_policy::boot()?;
        let channel = self.channel();
        #[cfg(unix)]
        if crate::services::agy_acp::plan::allows_input(
            crate::services::agy_acp::ENABLED.load(std::sync::atomic::Ordering::Relaxed),
            &self.0.data().provider,
            false,
        ) && let Some(target) = boot.agy_target(channel)
            && crate::services::turn_host::recorded_endpoint(channel, target.logical_channel())
                .is_some()
        {
            return Some(ProviderKind::Antigravity);
        }
        match boot.kind(channel)? {
            RuntimeHandoffKind::ClaudeTui => Some(ProviderKind::Claude),
            RuntimeHandoffKind::CodexTui => Some(ProviderKind::Codex),
            _ => None,
        }
    }
    fn root(&self) -> Option<PathBuf> {
        crate::config::runtime_root()
    }
    fn global_enabled(&self, display: Display) -> bool {
        display.global_enabled()
    }
    async fn reply(&self, content: String, ephemeral: bool) -> Result<(), Error> {
        if ephemeral {
            text_reply::send(
                self.0,
                CreateReply::default().content(content).ephemeral(true),
            )
            .await?;
        } else {
            text_reply::say(self.0, content).await?;
        }
        Ok(())
    }
}

/// /tool-call on|off|status — 이 채널의 도구 호출 카드를 켜거나 끄거나 상태를 봅니다
#[poise::command(slash_command, rename = "tool-call")]
pub(in crate::services::discord) async fn cmd_tool_call(
    ctx: Context<'_>,
    #[description = "on / off / status"] action: ToolCallAction,
) -> Result<(), Error> {
    run(&DiscordContext(ctx), Display::Tool, action).await
}

#[poise::command(slash_command, rename = "thinking")]
pub(in crate::services::discord) async fn cmd_thinking(
    ctx: Context<'_>,
    #[description = "on / off / status"] action: ToolCallAction,
) -> Result<(), Error> {
    run(&DiscordContext(ctx), Display::Thinking, action).await
}

#[cfg(test)]
#[path = "tool_call_tests.rs"]
mod tests;

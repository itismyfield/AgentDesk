use super::super::{Context, Data, Error};
use super::command_policy::TEXT_COMMANDS;
use crate::services::discord::text_reply;
use crate::services::provider::ProviderKind;

/// Discord rejects single messages over 2000 characters; keep headroom.
const HELP_MESSAGE_CHAR_BUDGET: usize = 1900;
/// Discord caps slash descriptions at 100 characters.
const HELP_DESCRIPTION_CHAR_LIMIT: usize = 100;

/// One help line. Descriptions that restate the usage as `/name [args] — text`
/// keep that usage; others get the bare command path.
fn slash_help_line(path: &str, description: Option<&str>) -> String {
    let description = description.unwrap_or("").trim();
    let (usage, text) = match description.trim_start_matches('`').split_once(" — ") {
        Some((usage, text)) if usage.starts_with(path) => {
            (usage.trim_end_matches('`').to_string(), text.trim())
        }
        _ => (path.to_string(), description),
    };
    let text = if text.chars().count() > HELP_DESCRIPTION_CHAR_LIMIT {
        let mut short: String = text.chars().take(HELP_DESCRIPTION_CHAR_LIMIT - 1).collect();
        short.push('…');
        short
    } else {
        text.to_string()
    };
    if text.is_empty() {
        format!("`{usage}`")
    } else {
        format!("`{usage}` — {text}")
    }
}

fn session_command_scope(name: &str) -> Option<String> {
    use crate::domain::provider::{SessionFeatures, provider_catalog};
    let supported: fn(&SessionFeatures) -> bool = match name {
        "effort" => |f| f.effort.is_ok(),
        "compact" => |f| f.compact.is_ok(),
        "resume" => |f| f.resume.is_ok(),
        "fast" => |f| f.fast.is_ok(),
        "usage" => |f| f.usage.is_ok(),
        "thinking" => |f| f.thinking.is_ok(),
        _ => return None,
    };
    let catalog = provider_catalog();
    let providers: Vec<_> = catalog
        .iter()
        .filter(|p| supported(&p.session_features))
        .map(|p| p.display_name)
        .collect();
    if providers.is_empty() {
        return Some(" (지원하는 provider 없음)".into());
    }
    (providers.len() < catalog.len()).then(|| format!(" ({}만)", providers.join("·")))
}

fn provider_limits(provider: &ProviderKind) -> Option<&'static str> {
    match provider {
        ProviderKind::Claude | ProviderKind::Unsupported(_) => None,
        ProviderKind::Codex => Some("Codex 채널에 없는 것: 자리를 비운 사이 요약, 예약 글 안내"),
        ProviderKind::Antigravity => Some(
            "Antigravity 채널에 없는 것: 빠른 모드, 하위 에이전트 카드, 백그라운드 완료 카드(끝날 때까지 턴이 이어짐), 자리를 비운 사이 요약, 예약 글 안내, 터미널에서 직접 입력, 읽기 도구만 허용한 채널",
        ),
    }
}

/// `/help` messages generated from the registered slash commands, each under
/// Discord's message limit. The risk-tier block is sent separately.
fn build_slash_help_messages(
    provider: &ProviderKind,
    commands: &[poise::Command<Data, Error>],
) -> Vec<String> {
    let provider_name = provider.display_name();
    let mut lines = vec![
        "**AgentDesk Discord Bot**".to_string(),
        format!("Chat with {provider_name}. Each channel gets an independent session."),
        format!("Any other message is sent to {provider_name}; send a file/photo to upload it."),
    ];
    lines.extend(provider_limits(provider).map(str::to_string));
    lines.extend([String::new(), "**Slash Commands**".to_string()]);
    for command in commands {
        if command.name == "terminal" && !provider.supports_tui_hosting() {
            continue;
        }
        let path = format!("/{}", command.name);
        let mut line = slash_help_line(&path, command.description.as_deref());
        if let Some(scope) = session_command_scope(&command.name) {
            line.push_str(&scope);
        }
        lines.push(line);
        for sub in &command.subcommands {
            let sub_path = format!("{path} {}", sub.name);
            lines.push(slash_help_line(&sub_path, sub.description.as_deref()));
        }
    }
    lines.push(String::new());
    lines.push("**Agent Text Commands** (plain messages, for agents)".to_string());
    for (_, _, line) in TEXT_COMMANDS {
        lines.push(line.to_string());
    }

    let mut messages = Vec::new();
    let mut current = String::new();
    for line in lines {
        if !current.is_empty() && current.len() + 1 + line.len() > HELP_MESSAGE_CHAR_BUDGET {
            messages.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(&line);
    }
    messages.push(current);
    messages
}

#[cfg(test)]
#[path = "help_tests.rs"]
mod tests;

/// /help — Show every registered slash command and the command risk tiers
#[poise::command(slash_command, rename = "help")]
pub(in crate::services::discord) async fn cmd_help(ctx: Context<'_>) -> Result<(), Error> {
    let messages =
        build_slash_help_messages(&ctx.data().provider, &ctx.framework().options().commands);
    for message in messages {
        text_reply::say(ctx, message).await?;
    }
    // Sent separately so each message stays under Discord's 2000-char limit.
    let risk_block = super::risk_tier_summary_for_help();
    text_reply::say(ctx, risk_block).await?;
    Ok(())
}

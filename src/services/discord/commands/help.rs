use super::super::{Data, Error, formatting::Context};
use super::text_command_match::TEXT_COMMANDS;
use crate::domain::provider::ProviderKind;
use crate::services::discord::a2ui::command::reply;

fn provider_limits(provider: &ProviderKind) -> Option<&'static str> {
    match provider {
        ProviderKind::Claude | ProviderKind::Unsupported(_) => None,
        ProviderKind::Codex => Some("Codex 채널에 없는 것: 자리를 비운 사이 요약, 예약 글 안내"),
        ProviderKind::Antigravity => Some(
            "Antigravity 채널에 없는 것: 빠른 모드, 하위 에이전트 카드, 백그라운드 완료 카드(끝날 때까지 턴이 이어짐), 자리를 비운 사이 요약, 예약 글 안내, 터미널에서 직접 입력, 읽기 도구만 허용한 채널",
        ),
    }
}

fn guide(provider: &ProviderKind, commands: &[poise::Command<Data, Error>]) -> String {
    let mut groups: [Vec<String>; 6] = Default::default();
    for command in commands {
        let (section, task) = match command.name.as_ref() {
            "status" => (0, "채널 상태"),
            "health" => (0, "서버 상태"),
            "usage" => (0, "사용량"),
            "help" => (0, "도움말"),
            "system-prompt" => (0, "기본 지침"),
            "queue" => (1, "기다리는 글"),
            "cancel-queued" => (1, "대기 취소"),
            "stop" => (1, "작업 중지"),
            "skill" => (2, "스킬 실행"),
            "resume" => (2, "이어 하기"),
            "compact" => (2, "요약"),
            "clear" => (2, "대화 비우기"),
            "restart" => (2, "다시 시작"),
            "model" => (3, "모델"),
            "effort" => (3, "추론 강도"),
            "fast" if matches!(provider, ProviderKind::Antigravity) => continue,
            "fast" => (3, "빠른 모드"),
            "tool-call" => (3, "도구 사용 표시"),
            "thinking" => (3, "생각 표시"),
            "usage-footer" => (3, "한도 표시"),
            "node" => (4, "실행 컴퓨터"),
            "sidecar" => (4, "화면 연결"),
            "terminal" if !provider.supports_tui_hosting() => continue,
            "terminal" => (4, "터미널"),
            "tuimode" => (4, "통신 방식"),
            "allowall" => (5, "공개 접근 권한"),
            _ => (4, ""),
        };
        groups[section].push(format!("`/{}` {task}", command.name));
        for sub in &command.subcommands {
            groups[section].push(format!("`/{} {}`", command.name, sub.name));
        }
    }
    let mut lines = vec![format!(
        "## 명령 안내\n{}에 글이나 파일을 보내면 이 채널에서 대화합니다.",
        provider.display_name()
    )];
    for (label, commands) in [
        "살펴보기",
        "대기열과 작업",
        "대화 관리",
        "AI와 표시 설정",
        "실행 환경",
        "소유자 전용",
    ]
    .into_iter()
    .zip(groups)
    {
        if !commands.is_empty() {
            lines.push(format!("**{label}**\n{}", commands.join(" · ")));
        }
    }
    let text = TEXT_COMMANDS
        .iter()
        .map(|(name, _, _)| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(" · ");
    lines.push(format!("**에이전트용 글 명령**\n{text}"));
    lines.extend(provider_limits(provider).map(str::to_owned));
    lines.push(super::command_policy::risk_tier_summary_for_help());
    lines.join("\n")
}

#[doc = "사용할 수 있는 명령을 하는 일별로 살펴봅니다"]
#[poise::command(slash_command, rename = "help")]
pub(in crate::services::discord) async fn cmd_help(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let text = guide(&ctx.data().provider, &ctx.framework().options().commands);
    reply(ctx, &text, None, vec![]).await.map(drop)
}

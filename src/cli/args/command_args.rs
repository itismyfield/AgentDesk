use clap::{Args, Subcommand};

use super::{AgentHandoffChannelKindArg, DoctorProfileArg, ReportProvider};

#[derive(Args)]
pub(crate) struct DcserverArgs {
    /// Bot token (defaults to configured Discord bots or AGENTDESK_TOKEN env)
    pub(crate) token: Option<String>,
}

#[derive(Args)]
pub(crate) struct RestartDcserverArgs {
    /// Discord channel ID for restart completion report
    #[arg(long)]
    pub(crate) report_channel_id: Option<u64>,
    /// Provider for restart report (claude or codex)
    #[arg(long, value_enum)]
    pub(crate) report_provider: Option<ReportProvider>,
    /// Existing message ID to edit for restart report
    #[arg(long)]
    pub(crate) report_message_id: Option<u64>,
}

#[derive(Args)]
pub(crate) struct DiscordSendfileArgs {
    /// File path to send
    pub(crate) path: String,
    /// Discord channel ID
    #[arg(long)]
    pub(crate) channel: u64,
    /// Authentication key hash
    #[arg(long)]
    pub(crate) key: String,
}

#[derive(Args)]
pub(crate) struct DiscordSendmessageArgs {
    /// Discord channel ID
    #[arg(long)]
    pub(crate) channel: u64,
    /// Message text
    #[arg(long)]
    pub(crate) message: String,
    /// Authentication key hash (optional; without it, configured bot tokens are tried sequentially until one succeeds)
    #[arg(long)]
    pub(crate) key: Option<String>,
}

#[derive(Args)]
pub(crate) struct SendArgs {
    #[arg(
        long,
        help = crate::services::discord::outbound::send_target::SEND_TARGET_CONTRACT
    )]
    pub(crate) target: String,
    /// Source label recorded in the send envelope
    #[arg(long)]
    pub(crate) source: Option<String>,
    /// Preferred Discord bot name
    #[arg(long)]
    pub(crate) bot: Option<String>,
    /// Message body
    #[arg(long)]
    pub(crate) content: String,
    #[arg(long, help = "Operation ID to reuse only when retrying the same send")]
    pub(crate) delivery_id: Option<String>,
}

#[derive(Args)]
pub(crate) struct SendToAgentArgs {
    /// Source agent id recorded in the message envelope
    #[arg(long = "from")]
    pub(crate) from_agent_id: String,
    /// Target agent id whose Discord channel binding is used
    #[arg(long = "to")]
    pub(crate) to_agent_id: String,
    /// Message body
    #[arg(long)]
    pub(crate) message: String,
    /// Target channel binding kind
    #[arg(long = "channel-kind", value_enum, default_value = "cc")]
    pub(crate) channel_kind: AgentHandoffChannelKindArg,
    /// Send the body without the automatic handoff prefix
    #[arg(long = "no-prefix")]
    pub(crate) no_prefix: bool,
    /// Required: `true` → 회신 필수, `false` → 회신 불필요.
    #[arg(long = "expect-reply", action = clap::ArgAction::Set, required = true)]
    pub(crate) expect_reply: bool,
    /// #3556 — reserve a headless turn on the target mailbox instead of
    /// posting a command-bot message. Authoritative wake-up: exits non-zero
    /// on 409 (mailbox busy). Mutually exclusive with the default
    /// message-post behavior.
    #[arg(long = "start-turn")]
    pub(crate) start_turn: bool,
    #[arg(
        long,
        conflicts_with = "start_turn",
        help = "Operation ID to reuse only when retrying the same command-bot message (not with --start-turn)"
    )]
    pub(crate) delivery_id: Option<String>,
}

#[derive(Args)]
pub(crate) struct DocsArgs {
    /// Optional docs category
    pub(crate) category: Option<String>,
    /// Emit flat endpoint list
    #[arg(long)]
    pub(crate) flat: bool,
}

#[derive(Args)]
pub(crate) struct GuideArgs {
    #[arg(help = "Guide topic (omit to list topics)")]
    pub(crate) topic: Option<String>,
}

#[derive(Args)]
pub(crate) struct ForceKillArgs {
    /// Session key
    #[arg(long = "session-key")]
    pub(crate) session_key: String,
}

#[derive(Args)]
pub(crate) struct GlobalStopArgs {
    #[arg(long, help = "Clear the stop and let waiting inputs start")]
    pub(crate) resume: bool,
    #[arg(long, conflicts_with = "resume", help = "Why everything is stopped")]
    pub(crate) reason: Option<String>,
}

#[derive(Args)]
pub(crate) struct ClaudeHookRelayArgs {
    /// Hook receiver base endpoint, e.g. http://127.0.0.1:49152
    #[arg(long)]
    pub(crate) endpoint: String,
    /// Provider id, e.g. claude
    #[arg(long)]
    pub(crate) provider: String,
    /// Claude hook event name, e.g. Stop or PreToolUse
    #[arg(long)]
    pub(crate) event: String,
    /// TUI session id assigned by AgentDesk
    #[arg(long = "session-id")]
    pub(crate) session_id: String,
}

#[derive(Args)]
pub(crate) struct CodexHookRelayArgs {
    /// Hook receiver base endpoint, e.g. http://127.0.0.1:49152
    #[arg(long)]
    pub(crate) endpoint: String,
    /// Provider id, e.g. codex
    #[arg(long)]
    pub(crate) provider: String,
    /// Codex hook event name, e.g. Stop or PreToolUse
    #[arg(long)]
    pub(crate) event: String,
    /// TUI session id assigned by AgentDesk
    #[arg(long = "session-id")]
    pub(crate) session_id: String,
}

#[derive(Args)]
pub(crate) struct DiagArgs {
    /// Agent ID or Discord channel ID
    pub(crate) identifier: String,
}

#[derive(Args)]
pub(crate) struct ApiArgs {
    #[arg(long, value_name = "ID", help = "Send this agent ID in X-Agent-Id")]
    pub(crate) agent: Option<String>,
    /// HTTP method (GET, POST, PATCH, PUT, DELETE)
    pub(crate) method: String,
    /// API path (e.g. /api/health)
    pub(crate) path: String,
    /// Optional JSON body
    pub(crate) body: Option<String>,
}

#[derive(Args)]
pub(crate) struct DoctorArgs {
    /// Apply safe local repairs before running diagnostics
    #[arg(long)]
    pub(crate) fix: bool,
    /// Allow doctor --fix to restart the dcserver service
    #[arg(long)]
    pub(crate) allow_restart: bool,
    /// Allow sending configured auth tokens to a non-loopback AGENTDESK_API_URL
    #[arg(long)]
    pub(crate) allow_remote: bool,
    /// Restrict checks to a profile
    #[arg(long, value_enum)]
    pub(crate) profile: Option<DoctorProfileArg>,
}

#[derive(Args)]
#[group(required = true, multiple = false)]
pub(crate) struct CardSource {
    #[arg(long)]
    pub(crate) file: Option<std::path::PathBuf>,
    #[arg(long)]
    pub(crate) stdin: bool,
    #[arg(
        value_name = "CARD",
        requires = "json",
        help = "Inline card supplied with --json <CARD>"
    )]
    pub(crate) inline: Option<String>,
}

#[derive(Args)]
pub(crate) struct DiscordSendcardArgs {
    #[arg(long)]
    pub(crate) channel: u64,
    #[command(flatten)]
    pub(crate) source: CardSource,
}

#[derive(Subcommand)]
pub(crate) enum RoutineAction {
    #[command(
        about = "한국어 이름과 한 줄 설명으로 루틴 등록",
        after_help = "예) agentdesk routine add --script-ref terms.js --schedule '0 9 * * *' --execution-mode script --name '용어 정리' --description '매일 아침 9시에 새 용어 세 개와 뜻을 기록해요.'
내장 감시는 처음 등록한 이름을 지시문으로 사용합니다."
    )]
    Add {
        #[arg(long)]
        script_ref: String,
        #[arg(long, help = "생략하면 정기 예약 없이 등록합니다")]
        schedule: Option<String>,
        #[arg(long)]
        agent_id: Option<String>,
        #[arg(long, value_parser = ["script", "thread", "channel"], default_value = "script")]
        execution_mode: String,
        #[arg(long, help = "한국어 이름")]
        name: Option<String>,
        #[arg(long, help = "언제 무엇을 해 주는지 한국어 한 줄로 입력하세요")]
        description: Option<String>,
        #[arg(long, help = "시험용 루틴으로 등록합니다")]
        test: bool,
    },
}

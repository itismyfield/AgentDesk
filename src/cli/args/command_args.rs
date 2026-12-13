//! Flags of `Commands` variants, kept in `Args` structs so clap builds each set in its own function.
//! Inlined, they share one debug stack frame that outgrows the 1 MiB Windows main-thread stack.

use clap::Args;

use super::{AgentHandoffChannelKindArg, DoctorProfileArg, QueryAction, ReportProvider};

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
pub(crate) struct DiscordSenddmArgs {
    /// Discord user ID
    #[arg(long)]
    pub(crate) user: u64,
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
    /// posting an announce message. Authoritative wake-up: exits non-zero
    /// on 409 (mailbox busy). Mutually exclusive with the default
    /// announce-post behavior.
    #[arg(long = "start-turn")]
    pub(crate) start_turn: bool,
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
pub(crate) struct ForceKillArgs {
    /// Session key
    #[arg(long = "session-key")]
    pub(crate) session_key: String,
    /// Requeue card after force-kill
    #[arg(long)]
    pub(crate) retry: bool,
}

#[derive(Args)]
pub(crate) struct CherryMergeArgs {
    /// Source branch to merge into main
    pub(crate) branch: String,
    /// Close the linked GitHub issue when it can be inferred uniquely
    #[arg(long)]
    pub(crate) close_issue: bool,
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
pub(crate) struct IsmcptoolArgs {
    /// Tool names to check
    #[arg(required = true)]
    pub(crate) tools: Vec<String>,
}

#[derive(Args)]
pub(crate) struct AddmcptoolArgs {
    /// Tool names to add
    #[arg(required = true)]
    pub(crate) tools: Vec<String>,
}

#[derive(Args)]
pub(crate) struct AdvanceArgs {
    /// GitHub issue number
    pub(crate) issue_number: String,
}

#[derive(Args)]
pub(crate) struct QueryArgs {
    #[command(subcommand)]
    pub(crate) action: Option<QueryAction>,
    /// Filter result rows. Repeatable. Format: `key:value`
    /// (e.g. `--filter status:pending`, `--filter dispatch_type:review`).
    #[arg(long = "filter", global = true)]
    pub(crate) filters: Vec<String>,
    /// Restrict to a specific agent_id when applicable.
    #[arg(long, global = true)]
    pub(crate) agent: Option<String>,
    /// Maximum rows to render per section (0 = unlimited).
    #[arg(long, global = true, default_value_t = 0)]
    pub(crate) limit: usize,
}

#[derive(Args)]
pub(crate) struct DiagArgs {
    /// Agent ID or Discord channel ID
    pub(crate) identifier: String,
}

#[derive(Args)]
pub(crate) struct ApiArgs {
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
    /// Allow doctor --fix to run SQLite schema repair and remove stale SQLite cache files
    #[arg(long)]
    pub(crate) repair_sqlite_cache: bool,
    /// Allow sending configured auth tokens to a non-loopback AGENTDESK_API_URL
    #[arg(long)]
    pub(crate) allow_remote: bool,
    /// Restrict checks to a profile
    #[arg(long, value_enum)]
    pub(crate) profile: Option<DoctorProfileArg>,
}

#[derive(Args)]
pub(crate) struct ActivityArgs {
    /// Window start. Accepts RFC3339 (`2026-05-19T23:10:00+09:00`),
    /// duration suffix (`24h`, `90m`, `7d`), or `since:<sha>` to anchor
    /// on a commit (commit time becomes the start).
    #[arg(long)]
    pub(crate) since: String,
    /// Optional window end (RFC3339). Defaults to `now` when omitted.
    #[arg(long)]
    pub(crate) until: Option<String>,
    /// Repository in owner/repo form. Defaults to the current
    /// repo's `origin` remote when omitted.
    #[arg(long)]
    pub(crate) repo: Option<String>,
    /// Skip the AgentDesk-side deploy / incident lookup (useful when
    /// the local API is offline). Pure git + gh report.
    #[arg(long = "no-agentdesk")]
    pub(crate) no_agentdesk: bool,
}

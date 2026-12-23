//! Discord command risk tiers and the agent text commands.
//!
//! `match_text_command` reads `!clear`, `!restart`, `!stop` and the removed text names.

/// Coarse risk tier for a Discord command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum CommandRisk {
    /// Inspection-only commands. Safe for any authorized chat user.
    ReadOnly,
    /// Changes per-channel session state but cannot escape the sandbox.
    /// Includes session resets (`clear`), in-flight turn cancellation
    /// (`stop`), and channel-scoped tmux respawn (`restart`).
    Mutating,
    /// Modifies who can access the bot or rotates secrets/credentials.
    /// Owner only; always allowed for owner, never for anyone else.
    CredentialSystem,
}

/// Session controls kept as text because agents cannot run slash commands; each
/// runs the same handler as its slash twin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum TextCommand {
    Clear,
    Restart,
    Stop,
}

/// Agent text commands with their `/help` line.
pub(super) const TEXT_COMMANDS: [(&str, TextCommand, &str); 3] = [
    (
        "!clear",
        TextCommand::Clear,
        "`!clear` — Clear AI conversation history",
    ),
    (
        "!restart",
        TextCommand::Restart,
        "`!restart` — Restart the provider session",
    ),
    (
        "!stop",
        TextCommand::Stop,
        "`!stop` — Stop current AI request",
    ),
];

/// Removed text command names, each with the registered slash command that replaces it.
const RETIRED_TEXT_COMMANDS: &[(&str, Option<&str>)] = &[
    ("!help", Some("/help")),
    ("!pwd", Some("/pwd")),
    ("!health", Some("/health")),
    ("!status", Some("/status")),
    ("!queue", Some("/queue")),
    ("!usage", Some("/usage")),
    ("!receipt", Some("/usage")),
    ("!skill", Some("/skill")),
    ("!cc", Some("/skill")),
    ("!model", Some("/model")),
    ("!fast", Some("/fast")),
    ("!allowall", Some("/allowall")),
    ("!vc", None),
    ("!metrics", None),
    ("!allowedtools", None),
    ("!sessions", None),
    ("!start", None),
    ("!down", None),
    ("!meeting", None),
    ("!deletesession", None),
    ("!debug", None),
    ("!shell", None),
    ("!allowed", None),
    ("!deadlock-recover", None),
    ("!machine-flip", None),
    ("!stuck-pr-rebase", None),
    ("!adduser", None),
    ("!removeuser", None),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum TextCommandMatch {
    Kept(TextCommand),
    /// A removed name and its replacement slash command, if any.
    Retired(&'static str, Option<&'static str>),
    /// The router's owner-only `!herdr consent retry` and `!herdr consent return`, in the
    /// exact forms it accepts.
    HerdrConsent,
}

pub(in crate::services::discord) fn match_text_command(text: &str) -> Option<TextCommandMatch> {
    let mut words = text.split_whitespace();
    let first = words.next()?;
    if let Some((_, command, _)) = TEXT_COMMANDS.iter().find(|(name, ..)| *name == first) {
        if *command == TextCommand::Clear && words.next().is_some() {
            return None;
        }
        return Some(TextCommandMatch::Kept(*command));
    }
    if let Some((name, replacement)) = RETIRED_TEXT_COMMANDS
        .iter()
        .find(|(name, _)| *name == first)
    {
        return Some(TextCommandMatch::Retired(name, *replacement));
    }
    let rest: Vec<&str> = words.collect();
    (first == "!herdr" && matches!(rest.as_slice(), ["consent", "retry" | "return"]))
        .then_some(TextCommandMatch::HerdrConsent)
}

/// Risk tier of every registered slash command.
pub(super) const SLASH_COMMAND_RISKS: &[(&str, CommandRisk)] = {
    use CommandRisk::*;
    &[
        ("/help", ReadOnly),
        ("/pwd", ReadOnly),
        ("/health", ReadOnly),
        ("/status", ReadOnly),
        ("/queue", ReadOnly),
        ("/usage", ReadOnly),
        ("/system-prompt", ReadOnly),
        ("/resume", Mutating),
        ("/skill", Mutating),
        ("/model", Mutating),
        ("/node", Mutating),
        ("/fast", Mutating),
        ("/tool-call", Mutating),
        ("/thinking", Mutating),
        ("/usage-footer", Mutating),
        ("/effort", Mutating),
        ("/compact", Mutating),
        ("/clear", Mutating),
        ("/stop", Mutating),
        ("/cancel-queued", Mutating),
        ("/restart", Mutating),
        ("/sidecar", Mutating),
        ("/allowall", CredentialSystem),
    ]
};

/// Short multi-line block for `/help`, listing the slash commands of
/// each tier in [`SLASH_COMMAND_RISKS`]; tiers without one are left out.
pub(in crate::services::discord) fn risk_tier_summary_for_help() -> String {
    let tiers = [
        (CommandRisk::ReadOnly, "read-only", "any authorized user"),
        (CommandRisk::Mutating, "mutating", "any authorized user"),
        (
            CommandRisk::CredentialSystem,
            "credential/system",
            "owner-only",
        ),
    ];
    let mut lines = vec!["**Command Risk Tiers** (slash commands)".to_string()];
    for (risk, label, access) in tiers {
        let names = SLASH_COMMAND_RISKS
            .iter()
            .filter(|(_, tier)| *tier == risk)
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(" ");
        if names.is_empty() {
            continue;
        }
        lines.push(format!("`{label}` ({access}): {names}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod command_policy_tests {
    use super::*;

    #[test]
    fn only_exact_command_words_are_text_commands() {
        use TextCommandMatch::*;
        let cases = [
            ("!clear", Some(Kept(TextCommand::Clear))),
            ("  !clear  ", Some(Kept(TextCommand::Clear))),
            ("!clear 뒤 답 누락은 왜이렇게 자주 실패하는거같지?", None),
            ("!clear\n이유가 궁금해", None),
            ("!restart", Some(Kept(TextCommand::Restart))),
            ("!restart now", Some(Kept(TextCommand::Restart))),
            ("!stop", Some(Kept(TextCommand::Stop))),
            ("!stop\nplease", Some(Kept(TextCommand::Stop))),
            ("!pwd", Some(Retired("!pwd", Some("/pwd")))),
            ("!shell ls", Some(Retired("!shell", None))),
            ("!herdr consent retry", Some(HerdrConsent)),
            ("!herdr consent retry now", None),
            ("!herdr consent return", Some(HerdrConsent)),
            ("!herdr consent return now", None),
            ("!herdr", None),
            ("!clearall", None),
            ("!Clear", None),
            ("! clear", None),
            ("!", None),
            ("!안녕", None),
            ("hello !clear", None),
            ("", None),
        ];
        for (text, expected) in cases {
            assert_eq!(match_text_command(text), expected, "{text:?}");
        }
        // The live intake routes by this test; a consent return read as chat would reach the
        // provider instead of the return hook.
        assert!(
            crate::services::discord::catch_up::handled_command::is_text_command(
                "<@1> !herdr consent return"
            )
        );
    }
}

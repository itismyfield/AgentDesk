#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum CommandRisk {
    ReadOnly,
    Mutating,
    CredentialSystem,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum TextCommand {
    Clear,
    Restart,
    Stop,
}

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

const RETIRED_TEXT_COMMANDS: &[(&str, Option<&str>)] = &[
    ("!help", Some("/help")),
    ("!pwd", None),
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
    Retired(&'static str, Option<&'static str>),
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
    None
}

pub(super) const SLASH_COMMAND_RISKS: &[(&str, CommandRisk)] = {
    use CommandRisk::*;
    &[
        ("/help", ReadOnly),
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
        ("/terminal", Mutating),
        ("/tuimode", Mutating),
        ("/sidecar", Mutating),
        ("/allowall", CredentialSystem),
    ]
};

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
            ("!pwd", Some(Retired("!pwd", None))),
            ("!shell ls", Some(Retired("!shell", None))),
            ("!hosted consent retry", None),
            ("!hosted consent retry now", None),
            ("!hosted consent return", None),
            ("!hosted consent return now", None),
            ("!hosted", None),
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
        assert!(
            !crate::services::discord::catch_up::handled_command::is_text_command(
                "<@1> !hosted consent return"
            )
        );
    }
}

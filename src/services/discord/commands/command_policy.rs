#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord) enum CommandRisk {
    ReadOnly,
    Mutating,
    CredentialSystem,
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
    #[test]
    fn only_exact_command_words_are_text_commands() {
        use super::super::text_command_match::{
            TextCommand, TextCommandMatch::*, match_text_command, match_text_command_for,
        };
        use super::super::tuimode::TuiMode;
        use crate::domain::host_observation::HostKind;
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
        for (text, expected) in [
            ("!tuimode", Some(Kept(TextCommand::TuiMode(None)))),
            (
                "!tuimode on",
                Some(Kept(TextCommand::TuiMode(Some(TuiMode::On)))),
            ),
            (
                "!tuimode off",
                Some(Kept(TextCommand::TuiMode(Some(TuiMode::Off)))),
            ),
            ("!tuimode on-new", None),
            ("!tuimode 왜 안 돼?", None),
            ("!tuimode off\n이어서", None),
            ("!tuimode on now", None),
            (
                "!terminal hc",
                Some(Kept(TextCommand::Terminal(HostKind::HerdrCore))),
            ),
            (
                "!terminal rex",
                Some(Kept(TextCommand::Terminal(HostKind::Rex))),
            ),
            ("!terminal", None),
            ("!terminal tmux", None),
            ("!terminal rex 왜 안 돼?", None),
        ] {
            assert_eq!(match_text_command_for(text, false), None, "{text:?}");
            assert_eq!(match_text_command_for(text, true), expected, "{text:?}");
        }
        assert!(!crate::services::discord::commands::is_text_command(
            "<@1> !hosted consent return"
        ));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandRisk {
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
        ("/find", ReadOnly),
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

pub(crate) fn risk_tier_summary_for_help() -> String {
    let count = SLASH_COMMAND_RISKS
        .iter()
        .filter(|(_, risk)| *risk == CommandRisk::Mutating)
        .count();
    format!("설정이나 작업을 바꾸는 명령 {count}개는 허용된 사용자만 실행할 수 있어요.")
}

#[cfg(test)]
#[path = "command_policy/command_policy_tests"]
mod command_policy_tests {
    #[test]
    fn only_exact_command_words_are_text_commands() {
        use super::super::text_command_match::TuiMode;
        use super::super::text_command_match::{
            TextCommand, TextCommandMatch::*, match_text_command, match_text_command_for,
        };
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
            ("/model auto", Some(Kept(TextCommand::AutoModel))),
            ("/model Auto\n", Some(Kept(TextCommand::AutoModel))),
            ("/model", None),
            ("/model auto 해줘", None),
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
        let guide = Some(Retired("!model", Some("/model")));
        assert_eq!(match_text_command_for("!model codex", false), guide);
        for text in ["!model", "!model unknown", "!model codex\nclaude"] {
            assert_eq!(match_text_command_for(text, true), guide);
        }
        assert_eq!(
            match_text_command_for("!model Codex", true),
            Some(Kept(TextCommand::Model(
                crate::domain::provider::ProviderKind::Codex
            )))
        );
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
            ("!terminal hc", Some(Kept(TextCommand::Terminal("hc")))),
            ("!terminal rex", Some(Kept(TextCommand::Terminal("rex")))),
            ("!terminal", None),
            ("!terminal tmux", None),
            ("!terminal rex 왜 안 돼?", None),
        ] {
            assert_eq!(match_text_command_for(text, false), None, "{text:?}");
            assert_eq!(match_text_command_for(text, true), expected, "{text:?}");
        }
        assert!(
            !crate::services::chat::actions::text_command_match::is_text_command(
                "<@1> !hosted consent return"
            )
        );
    }
}

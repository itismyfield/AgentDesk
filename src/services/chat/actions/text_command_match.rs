use crate::domain::host_observation::hosted_kinds;
use crate::domain::provider::ProviderKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq, poise::ChoiceParameter)]
pub enum TuiMode {
    #[name = "on"]
    On,
    #[name = "off"]
    Off,
    #[name = "on-new"]
    OnNew,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextCommand {
    Clear,
    Restart,
    Stop,
    Model(ProviderKind),
    AutoModel,
    TuiMode(Option<TuiMode>),
    Terminal(&'static str),
}

pub const TEXT_COMMANDS: [(&str, TextCommand, &str); 3] = [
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextCommandMatch {
    Kept(TextCommand),
    Retired(&'static str, Option<&'static str>),
}

pub fn match_text_command(text: &str) -> Option<TextCommandMatch> {
    match_text_command_for(
        text,
        matches!(crate::config::test_instance::current(), Ok(Some(_))),
    )
}

pub(super) fn match_text_command_for(text: &str, test_instance: bool) -> Option<TextCommandMatch> {
    let mut words = text.split_whitespace();
    let first = words.next()?;
    if first == "/model"
        && let (Some(mode), None) = (words.next(), words.next())
        && mode.eq_ignore_ascii_case("auto")
    {
        return Some(TextCommandMatch::Kept(TextCommand::AutoModel));
    }
    if test_instance
        && first == "!model"
        && let (Some(name), None) = (words.next(), words.next())
        && let Some(provider) = ProviderKind::from_str(name).filter(ProviderKind::is_supported)
    {
        return Some(TextCommandMatch::Kept(TextCommand::Model(provider)));
    }
    if test_instance && first == "!tuimode" {
        let mode = match (words.next(), words.next()) {
            (None, _) => None,
            (Some("on"), None) => Some(TuiMode::On),
            (Some("off"), None) => Some(TuiMode::Off),
            _ => return None,
        };
        return Some(TextCommandMatch::Kept(TextCommand::TuiMode(mode)));
    }
    if test_instance && first == "!terminal" {
        let asked = words.next()?;
        let engine = hosted_kinds()
            .map(|kind| kind.label())
            .find(|label| *label == asked)?;
        return match words.next() {
            None => Some(TextCommandMatch::Kept(TextCommand::Terminal(engine))),
            Some(_) => None,
        };
    }
    if let Some((_, command, _)) = TEXT_COMMANDS.iter().find(|(name, ..)| *name == first) {
        if *command == TextCommand::Clear && words.next().is_some() {
            return None;
        }
        return Some(TextCommandMatch::Kept(command.clone()));
    }
    RETIRED_TEXT_COMMANDS
        .iter()
        .find(|(name, _)| *name == first)
        .map(|&(name, replacement)| TextCommandMatch::Retired(name, replacement))
}

pub(in crate::services::chat) fn is_stop_command(text: &str) -> bool {
    matches!(
        match_text_command_for(without_leading_mention(text), false),
        Some(TextCommandMatch::Kept(TextCommand::Stop))
    )
}

pub fn is_text_command(text: &str) -> bool {
    match_text_command(without_leading_mention(text)).is_some()
}

fn without_leading_mention(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("<@") else {
        return text;
    };
    let rest = rest.strip_prefix('!').unwrap_or(rest);
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    match rest[digits..].strip_prefix('>') {
        Some(body) if digits > 0 => body.trim_start(),
        _ => text,
    }
}

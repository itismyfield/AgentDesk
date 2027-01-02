use std::borrow::Cow;
use std::sync::OnceLock;

use crate::domain::outbound::alert_origin::{encode_origin_marker, strip_operational_alert_origin};

use crate::domain::ids::{ChannelId, MessageId, UserId};

const MONITOR_AUTO_TURN_ORIGIN_LITERAL: &str = "[origin=monitor_auto_turn]";

fn hidden_monitor_auto_turn_origin_marker() -> &'static str {
    static MARKER: OnceLock<String> = OnceLock::new();
    MARKER.get_or_init(|| encode_origin_marker(MONITOR_AUTO_TURN_ORIGIN_LITERAL))
}

pub fn strip_monitor_auto_turn_origin<'a>(text: &'a str) -> (Cow<'a, str>, bool) {
    if let Some(rest) = text.strip_prefix(hidden_monitor_auto_turn_origin_marker()) {
        return (Cow::Borrowed(rest), true);
    }

    if let Some(rest) = text.strip_prefix(MONITOR_AUTO_TURN_ORIGIN_LITERAL) {
        return (Cow::Owned(rest.trim_start().to_string()), true);
    }

    (Cow::Borrowed(text), false)
}

pub fn has_non_turn_provenance(text: &str) -> bool {
    let (without_alert, has_operational_alert) = strip_operational_alert_origin(text);
    let (_, has_monitor_origin) = strip_monitor_auto_turn_origin(without_alert.as_ref());
    has_operational_alert || has_monitor_origin
}

fn has_operational_alert_provenance(text: &str) -> bool {
    strip_operational_alert_origin(text).1
}

pub fn is_allowed_turn_sender(
    allowed_bot_ids: &[u64],
    command_bot_id: Option<u64>,
    author_id: u64,
    author_is_bot: bool,
    text: &str,
) -> bool {
    if command_bot_id.is_some_and(|id| id == author_id) {
        if has_operational_alert_provenance(text) {
            return false;
        }
        return !is_legacy_announce_issue_card(text);
    }
    if allowed_bot_ids.contains(&author_id) {
        return !has_operational_alert_provenance(text) && !text.trim_start().starts_with("-# ⌨️ ");
    }
    !author_is_bot
}

fn is_legacy_announce_issue_card(text: &str) -> bool {
    let head = text.trim_start();
    if head.starts_with("📋 **새 이슈 #") {
        return true;
    }
    if let Some(rest) = head.strip_prefix("✅ **#") {
        let digits_end = rest
            .char_indices()
            .find(|(_, ch)| !ch.is_ascii_digit())
            .map(|(idx, _)| idx)
            .unwrap_or(rest.len());
        if digits_end > 0 && rest[digits_end..].starts_with(" 완료** —") {
            return true;
        }
    }
    false
}

#[derive(Debug)]
pub enum TurnMessageRejection {
    SystemKind,
    SelfAuthored,
    RegisteredSlash,
    HumanMention { single_target: bool },
}

#[derive(Clone, Copy, Default)]
pub struct TurnBotIds<'a> {
    pub allowed: &'a [u64],
    pub command: Option<u64>,
    pub notify: Option<u64>,
}

impl TurnBotIds<'_> {
    pub fn is_known_sender(self, id: u64) -> bool {
        self.allowed.contains(&id) || self.command == Some(id)
    }

    fn is_known_target(self, id: u64) -> bool {
        self.is_known_sender(id) || self.notify == Some(id)
    }
}

pub struct TurnMessage<'a> {
    pub channel: ChannelId,
    pub message: MessageId,
    pub author: UserId,
    pub author_is_bot: bool,
    pub ordinary_or_reply: bool,
    pub interaction_response: bool,
    pub human_origin: bool,
    pub forwarded: bool,
    pub has_attachments: bool,
    pub content: &'a str,
    pub people: Vec<(u64, bool)>,
}

pub fn turn_message_rejection(
    message: &TurnMessage<'_>,
    current_bot_id: Option<u64>,
    known_slash_commands: Option<&std::collections::HashSet<String>>,
    bot_ids: TurnBotIds<'_>,
) -> Option<TurnMessageRejection> {
    if !message.ordinary_or_reply
        || (message.interaction_response && bot_ids.command == Some(message.author.get()))
    {
        return Some(TurnMessageRejection::SystemKind);
    }
    if Some(message.author.get()) == current_bot_id {
        return Some(TurnMessageRejection::SelfAuthored);
    }
    if should_skip_registered_slash_message(message.content, known_slash_commands) {
        return Some(TurnMessageRejection::RegisteredSlash);
    }
    let mut people = message.people.iter().copied().filter(|&(id, bot)| {
        !bot && id != message.author.get()
            && Some(id) != current_bot_id
            && !bot_ids.is_known_target(id)
    });
    let (first, _) = people.next()?;
    Some(TurnMessageRejection::HumanMention {
        single_target: people.all(|(id, _)| id == first),
    })
}

pub fn should_skip_for_missing_required_mention(
    required_channel_ids: &[u64],
    effective_channel_id: ChannelId,
    explicitly_mentioned: bool,
) -> bool {
    required_channel_ids
        .iter()
        .any(|&id| id == 0 || id == effective_channel_id.get())
        && !explicitly_mentioned
}

pub fn should_admit_turn_message(bot_ids: TurnBotIds<'_>, message: &TurnMessage<'_>) -> bool {
    let text = message.content.trim();
    is_allowed_turn_sender(
        bot_ids.allowed,
        bot_ids.command,
        message.author.get(),
        message.author_is_bot,
        text,
    ) && !has_non_turn_provenance(text)
}

pub fn tracks_live_position(
    in_group: bool,
    forwarded: bool,
    content: &str,
    known_slash_commands: Option<&std::collections::HashSet<String>>,
    text_command: bool,
) -> bool {
    in_group
        && !should_skip_registered_slash_message(content, known_slash_commands)
        && (forwarded || !text_command)
}

pub fn should_skip_registered_slash_message(
    content: &str,
    known_slash_commands: Option<&std::collections::HashSet<String>>,
) -> bool {
    if !content.starts_with('/') {
        return false;
    }

    let command_name = content[1..].split_whitespace().next().unwrap_or("");
    if command_name.is_empty() {
        return false;
    }

    known_slash_commands.is_some_and(|set| set.contains(command_name))
}

#[cfg(test)]
#[path = "admission/allowed_turn_sender_tests"]
mod allowed_turn_sender_tests {
    use super::{has_non_turn_provenance, is_allowed_turn_sender};
    use crate::domain::outbound::alert_origin::prepend_operational_alert_origin;

    const ANNOUNCE_ID: u64 = 1001;
    const OTHER_BOT_ID: u64 = 2002;
    const HUMAN_ID: u64 = 3003;

    #[test]
    fn announce_bot_triggers_without_dispatch_marker() {
        assert!(is_allowed_turn_sender(
            &[ANNOUNCE_ID, OTHER_BOT_ID],
            Some(ANNOUNCE_ID),
            ANNOUNCE_ID,
            true,
            "PM triage: please pick up issue #42",
        ));
    }

    #[test]
    fn announce_bot_with_dispatch_marker_triggers() {
        assert!(is_allowed_turn_sender(
            &[ANNOUNCE_ID],
            Some(ANNOUNCE_ID),
            ANNOUNCE_ID,
            true,
            "DISPATCH:1f3c2b1a-0000-4000-8000-000000000000\n── implementation dispatch ──",
        ));
    }

    #[test]
    fn announce_authored_operational_alert_does_not_trigger() {
        let body = "DISPATCH:1f3c2b1a-0000-4000-8000-000000000000\nwatchdog alert";
        let marked = prepend_operational_alert_origin(body);
        let monitor = format!("{}{body}", super::hidden_monitor_auto_turn_origin_marker());
        assert_ne!(marked, monitor);
        for (text, literal) in [
            (&marked, "[origin=operational_alert]"),
            (&monitor, "[origin=monitor_auto_turn]"),
        ] {
            let bits: Vec<_> = text.strip_suffix(body).unwrap().chars().collect();
            assert_eq!(bits.len(), literal.len() * 8);
            for (chunk, expected) in bits.chunks_exact(8).zip(literal.bytes()) {
                let byte = chunk.iter().fold(0u8, |acc, &bit| match bit {
                    '\u{200B}' => acc << 1,
                    '\u{200C}' => (acc << 1) | 1,
                    _ => panic!("invalid origin bit"),
                });
                assert_eq!(byte, expected);
            }
        }
        let id = ANNOUNCE_ID;
        assert!(has_non_turn_provenance(&marked));
        assert!(!is_allowed_turn_sender(&[id], Some(id), id, true, &marked));
        let inline_body = "-# DISPATCH:inline watchdog alert";
        let inline = format!(
            "-# {}",
            prepend_operational_alert_origin("DISPATCH:inline watchdog alert")
        );
        assert!(
            !is_allowed_turn_sender(&[id], Some(id), id, true, &inline),
            "inline operational alert must be rejected by the real intake loop guard"
        );
        assert!(has_non_turn_provenance(&inline));
        let (stripped, marked) =
            crate::domain::outbound::alert_origin::strip_operational_alert_origin(&inline);
        assert!(marked);
        assert_eq!(stripped, inline_body);
        assert!(!is_allowed_turn_sender(
            &[OTHER_BOT_ID],
            None,
            OTHER_BOT_ID,
            true,
            &inline,
        ));
    }

    #[test]
    fn announce_bot_legacy_issue_card_is_suppressed() {
        assert!(!is_allowed_turn_sender(
            &[ANNOUNCE_ID],
            Some(ANNOUNCE_ID),
            ANNOUNCE_ID,
            true,
            "📋 **새 이슈 #42** — fix the thing\n> 상태: 🟡 open",
        ));
        assert!(!is_allowed_turn_sender(
            &[ANNOUNCE_ID],
            Some(ANNOUNCE_ID),
            ANNOUNCE_ID,
            true,
            "✅ **#42 완료** — fix the thing",
        ));
    }

    #[test]
    fn allowed_bot_accepts_body_and_attachments() {
        assert!(is_allowed_turn_sender(
            &[OTHER_BOT_ID],
            None,
            OTHER_BOT_ID,
            true,
            ""
        ));
        assert!(is_allowed_turn_sender(
            &[ANNOUNCE_ID, OTHER_BOT_ID],
            Some(ANNOUNCE_ID),
            OTHER_BOT_ID,
            true,
            "just a status note, no marker",
        ));
        assert!(is_allowed_turn_sender(
            &[ANNOUNCE_ID, OTHER_BOT_ID],
            Some(ANNOUNCE_ID),
            OTHER_BOT_ID,
            true,
            "DISPATCH:1f3c2b1a-0000-4000-8000-000000000000",
        ));
    }

    #[test]
    fn human_message_is_unaffected() {
        assert!(is_allowed_turn_sender(
            &[ANNOUNCE_ID],
            Some(ANNOUNCE_ID),
            HUMAN_ID,
            false,
            "hello agent",
        ));
        assert!(!is_allowed_turn_sender(
            &[ANNOUNCE_ID],
            Some(ANNOUNCE_ID),
            OTHER_BOT_ID,
            true,
            "spam",
        ));
    }

    #[test]
    fn human_visible_operational_marker_is_allowed_but_bot_marker_is_rejected() {
        let visible_marker = "[origin=operational_alert]please resume my work";
        assert!(is_allowed_turn_sender(
            &[ANNOUNCE_ID],
            Some(ANNOUNCE_ID),
            HUMAN_ID,
            false,
            visible_marker,
        ));
        assert!(!is_allowed_turn_sender(
            &[ANNOUNCE_ID],
            Some(ANNOUNCE_ID),
            ANNOUNCE_ID,
            true,
            visible_marker,
        ));
    }
}

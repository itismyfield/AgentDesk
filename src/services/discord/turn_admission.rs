use std::borrow::Cow;
use std::sync::OnceLock;

use super::SharedData;

use crate::domain::outbound::alert_origin::{encode_origin_marker, strip_operational_alert_origin};

const MONITOR_AUTO_TURN_ORIGIN_LITERAL: &str = "[origin=monitor_auto_turn]";

fn hidden_monitor_auto_turn_origin_marker() -> &'static str {
    static MARKER: OnceLock<String> = OnceLock::new();
    MARKER.get_or_init(|| encode_origin_marker(MONITOR_AUTO_TURN_ORIGIN_LITERAL))
}

pub fn prepend_monitor_auto_turn_origin(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{}{}", hidden_monitor_auto_turn_origin_marker(), trimmed)
    }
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

pub(super) fn should_process_allowed_bot_turn_text(text: &str) -> bool {
    let (sanitized, has_monitor_origin) = strip_monitor_auto_turn_origin(text);
    has_monitor_origin || sanitized.trim_start().starts_with("DISPATCH:")
}
pub fn is_allowed_turn_sender(
    allowed_bot_ids: &[u64],
    announce_bot_id: Option<u64>,
    author_id: u64,
    author_is_bot: bool,
    text: &str,
) -> bool {
    if announce_bot_id.is_some_and(|id| id == author_id) {
        if has_operational_alert_provenance(text) {
            return false;
        }
        return !is_legacy_announce_issue_card(text);
    }
    if allowed_bot_ids.contains(&author_id) {
        if has_operational_alert_provenance(text) {
            return false;
        }
        return should_process_allowed_bot_turn_text(text);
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

#[cfg(test)]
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
        let monitor = super::prepend_monitor_auto_turn_origin(body);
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
    fn non_announce_allowed_bot_still_requires_dispatch_marker() {
        assert!(!is_allowed_turn_sender(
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

pub async fn resolve_announce_bot_user_id(shared: &SharedData) -> Option<u64> {
    let registry = shared.health_registry()?;
    registry
        .utility_bot_user_id(crate::domain::bot_role::UtilityBotRole::Announce)
        .await
}

pub fn should_phase2_recover_message(
    message_id: u64,
    checkpoint: Option<u64>,
    existing_ids: &std::collections::HashSet<u64>,
) -> bool {
    if existing_ids.contains(&message_id) {
        return false;
    }
    if checkpoint.is_some_and(|saved| message_id <= saved) {
        return false;
    }
    true
}

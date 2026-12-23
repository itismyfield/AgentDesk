//! #3089 A0: shared `ReplaceLongMessageOutcome` disposition policy.
//!
//! #4353: this module is pure disposition logic — no tmux, no unix syscalls, no
//! imports at all. It used to be declared `#[cfg(unix)]` in `discord/mod.rs`,
//! which only reflected that its first callers were unix-only. `formatting`,
//! `gateway`, `long_send_rollback`, `bridge_gateway`, `terminal_delivery` and
//! `turn_output_controller` all reference it unguarded, so the gate broke every
//! non-unix build (34 errors, nightly red for 5 days).

enum_labels!(
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WatcherSendFailureClass {
        Transient => "transient",
        Permanent => "permanent",
        RollbackIncomplete => "rollback_incomplete",
    }
    pub(super) fn as_str(self) -> &'static str
);

const WATCHER_SEND_FAILURE_CLASS_PREFIX: &str = "[agentdesk-watcher-send-failure-class:";

pub fn watcher_send_failure_classified_message(
    class: WatcherSendFailureClass,
    message: impl std::fmt::Display,
) -> String {
    let message = message.to_string();
    let message = strip_watcher_send_failure_class_marker(&message);
    format!(
        "{WATCHER_SEND_FAILURE_CLASS_PREFIX}{}] {message}",
        class.as_str()
    )
}

fn parse_watcher_send_failure_class_marker(message: &str) -> Option<WatcherSendFailureClass> {
    let rest = message.strip_prefix(WATCHER_SEND_FAILURE_CLASS_PREFIX)?;
    let (class, _) = rest.split_once(']')?;
    match class {
        "transient" => Some(WatcherSendFailureClass::Transient),
        "permanent" => Some(WatcherSendFailureClass::Permanent),
        "rollback_incomplete" => Some(WatcherSendFailureClass::RollbackIncomplete),
        _ => None,
    }
}

pub fn strip_watcher_send_failure_class_marker(message: &str) -> &str {
    let mut unmarked = message;
    loop {
        let Some(rest) = unmarked.strip_prefix(WATCHER_SEND_FAILURE_CLASS_PREFIX) else {
            return unmarked;
        };
        let Some((class, rest)) = rest.split_once(']') else {
            return unmarked;
        };
        match class {
            "transient" | "permanent" | "rollback_incomplete" => {
                unmarked = rest.strip_prefix(' ').unwrap_or(rest);
            }
            _ => return unmarked,
        }
    }
}

/// Pure status classifier for watcher terminal send failures. Retry is allowed
/// only for Discord rate limits, server errors, and request-timeout style
/// failures; ordinary 4xx responses are permanent for this turn.
pub(super) fn classify_watcher_send_failure_status(status: u16) -> WatcherSendFailureClass {
    if status == 429 || status == 408 || (500..=599).contains(&status) {
        WatcherSendFailureClass::Transient
    } else if (400..=499).contains(&status) {
        WatcherSendFailureClass::Permanent
    } else {
        WatcherSendFailureClass::Transient
    }
}

fn contains_status_code_token(message: &str, code: &str) -> bool {
    message.match_indices(code).any(|(index, _)| {
        let before = message[..index].chars().next_back();
        let after = message[index + code.len()..].chars().next();
        !before.is_some_and(|ch| ch.is_ascii_digit())
            && !after.is_some_and(|ch| ch.is_ascii_digit())
    })
}

fn contains_4xx_status_code_token(message: &str) -> bool {
    (400..=499).any(|status| contains_status_code_token(message, &status.to_string()))
}

/// Pure string classifier for flattened send errors. Serenity often drops the
/// HTTP status from Display, so match the durable Discord error text first.
/// Unknown flattened strings stay retry-safe: they are ambiguous transport
/// evidence, not proof that Discord rejected the delivery permanently.
pub(in crate::services::discord) fn classify_watcher_send_failure_message(
    message: &str,
) -> WatcherSendFailureClass {
    if let Some(class) = parse_watcher_send_failure_class_marker(message) {
        return class;
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("cleanup incomplete")
        || lower.contains("cleanup in progress")
        || lower.contains("rollback state was not durable")
        || lower.contains("rollback state was not cleared")
    {
        return WatcherSendFailureClass::RollbackIncomplete;
    }
    if lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("ratelimit")
        || lower.contains("rate limited")
        || lower.contains("too many requests")
        || contains_status_code_token(&lower, "429")
    {
        return WatcherSendFailureClass::Transient;
    }
    const TRANSIENT_PATTERNS: &[&str] = &[
        "5xx",
        "bad gateway",
        "could not decode json when receiving error response",
        "gateway timeout",
        "internal server error",
        "server error",
        "service unavailable",
        "timeout",
        "timed out",
        "temporary",
        "temporarily",
        "connection",
        "network",
        "transport",
        "error while sending http request",
    ];
    if TRANSIENT_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
        || ["500", "502", "503", "504"]
            .iter()
            .any(|code| contains_status_code_token(&lower, code))
        || lower.trim().is_empty()
    {
        return WatcherSendFailureClass::Transient;
    }
    const PERMANENT_PATTERNS: &[&str] = &[
        "unknown channel",
        "unknown message",
        "missing access",
        "missing permissions",
        "invalid form body",
        "invalid webhook",
        "cannot send messages",
        "cannot edit a message authored by another user",
        "base_type_max_length",
        "2000 or fewer in length",
        "you are not allowed",
    ];
    if PERMANENT_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
        || contains_4xx_status_code_token(&lower)
    {
        return WatcherSendFailureClass::Permanent;
    }
    WatcherSendFailureClass::Transient
}

/// Classify a boxed send error: prefer typed serenity HTTP status when the
/// source chain still has it, then fall back to the flattened Display string.
pub fn classify_watcher_send_failure(
    error: &(dyn std::error::Error + 'static),
) -> WatcherSendFailureClass {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = current {
        if let Some(poise::serenity_prelude::Error::Http(http_err)) =
            err.downcast_ref::<poise::serenity_prelude::Error>()
        {
            if let Some(status) = http_err.status_code() {
                return classify_watcher_send_failure_status(status.as_u16());
            }
        }
        current = err.source();
    }
    classify_watcher_send_failure_message(&error.to_string())
}

/// #2757 disposition for the `SentFallbackAfterEditFailure` arm shared by
/// session_relay_sink and standby_relay: after a fallback send the original
/// msg_id is preserved (never deleted) and the turn is still treated as
/// delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditFailFallbackDisposition {
    /// Fallback send succeeded — treat as delivered AND keep the original
    /// message (the #2757 preserve arm).
    DeliveredPreserveOriginal,
}

/// The sink/standby disposition for `SentFallbackAfterEditFailure`. Centralizes
/// the #2757 rule so a cutover that re-introduces a delete is caught: this must
/// stay `DeliveredPreserveOriginal` (delivered = true, delete_original = false).
pub fn edit_fail_fallback_disposition() -> EditFailFallbackDisposition {
    EditFailFallbackDisposition::DeliveredPreserveOriginal
}

impl EditFailFallbackDisposition {
    pub fn deletes_original(self) -> bool {
        match self {
            Self::DeliveredPreserveOriginal => false,
        }
    }
}

#[cfg(test)]
mod a0_replace_outcome_policy_tests {
    use super::{
        EditFailFallbackDisposition, WatcherSendFailureClass,
        classify_watcher_send_failure_message, classify_watcher_send_failure_status,
        edit_fail_fallback_disposition, strip_watcher_send_failure_class_marker,
        watcher_send_failure_classified_message,
    };

    #[test]
    fn watcher_send_failure_status_classifies_transient_vs_permanent_4154() {
        for status in [408, 429, 500, 502, 503, 504] {
            assert_eq!(
                classify_watcher_send_failure_status(status),
                WatcherSendFailureClass::Transient,
                "{status} should rewind"
            );
        }
        for status in [400, 401, 403, 404, 410, 422] {
            assert_eq!(
                classify_watcher_send_failure_status(status),
                WatcherSendFailureClass::Permanent,
                "{status} should not rewind"
            );
        }
    }

    #[test]
    fn watcher_send_failure_message_classifies_flattened_discord_errors_4154() {
        for message in [
            "Missing Access",
            "Unknown Channel",
            "Invalid Form Body",
            "403 Forbidden",
            "404 Not Found",
        ] {
            assert_eq!(
                classify_watcher_send_failure_message(message),
                WatcherSendFailureClass::Permanent,
                "{message:?} should not rewind"
            );
        }
        for message in [
            "Error while sending HTTP request.",
            "operation timed out",
            "discord 5xx",
            "Internal Server Error",
            "503 Service Unavailable",
            "[Serenity] Could not decode json when receiving error response from discord:",
            "You are being rate limited.",
            "fake replace failure",
            "",
        ] {
            assert_eq!(
                classify_watcher_send_failure_message(message),
                WatcherSendFailureClass::Transient,
                "{message:?} should rewind"
            );
        }
        assert_eq!(
            classify_watcher_send_failure_message("previous chunk cleanup incomplete"),
            WatcherSendFailureClass::RollbackIncomplete
        );
    }

    #[test]
    fn watcher_send_failure_message_classifies_flattened_4xx_status_tokens_permanent_4115() {
        for message in ["413 Payload Too Large", "409 Conflict"] {
            assert_eq!(
                classify_watcher_send_failure_message(message),
                WatcherSendFailureClass::Permanent,
                "{message:?} should not rewind"
            );
        }
        for message in ["429", "503", "unclassified flattened watcher send error"] {
            assert_eq!(
                classify_watcher_send_failure_message(message),
                WatcherSendFailureClass::Transient,
                "{message:?} should rewind"
            );
        }
    }

    #[test]
    fn watcher_send_failure_message_honors_structured_class_marker_4154() {
        let marked = watcher_send_failure_classified_message(
            WatcherSendFailureClass::Transient,
            "[Serenity] Could not decode json when receiving error response from discord:",
        );
        assert_eq!(
            classify_watcher_send_failure_message(&marked),
            WatcherSendFailureClass::Transient
        );

        let marked_permanent = watcher_send_failure_classified_message(
            WatcherSendFailureClass::Permanent,
            "Error while sending HTTP request.",
        );
        assert_eq!(
            classify_watcher_send_failure_message(&marked_permanent),
            WatcherSendFailureClass::Permanent,
            "structured class must beat fallback string sniffing"
        );

        let reclassified = watcher_send_failure_classified_message(
            WatcherSendFailureClass::Permanent,
            watcher_send_failure_classified_message(
                WatcherSendFailureClass::Transient,
                "Error while sending HTTP request.",
            ),
        );
        assert_eq!(
            classify_watcher_send_failure_message(&reclassified),
            WatcherSendFailureClass::Permanent,
            "outer classification should replace an existing prefix marker"
        );
        assert_eq!(
            strip_watcher_send_failure_class_marker(&reclassified),
            "Error while sending HTTP request."
        );
    }

    #[test]
    fn watcher_send_failure_strip_class_marker_removes_only_valid_prefix_4154() {
        let marked = watcher_send_failure_classified_message(
            WatcherSendFailureClass::RollbackIncomplete,
            "cleanup incomplete",
        );
        assert_eq!(
            strip_watcher_send_failure_class_marker(&marked),
            "cleanup incomplete"
        );
        let double_marked = format!(
            "{}{}",
            watcher_send_failure_classified_message(WatcherSendFailureClass::Transient, ""),
            marked
        );
        assert_eq!(
            strip_watcher_send_failure_class_marker(&double_marked),
            "cleanup incomplete",
            "legacy repeated leading class markers should all be stripped"
        );

        let embedded = format!("log context: {marked}");
        assert_eq!(
            strip_watcher_send_failure_class_marker(&embedded),
            embedded,
            "only a leading valid class marker is stripped"
        );

        let unknown = "[agentdesk-watcher-send-failure-class:unknown] cleanup incomplete";
        assert_eq!(strip_watcher_send_failure_class_marker(unknown), unknown);
    }

    #[test]
    fn watcher_send_failure_message_status_codes_need_digit_boundaries_4154() {
        assert_eq!(
            classify_watcher_send_failure_message(
                "403 Forbidden (Missing Access) in channel 1503256552000000502"
            ),
            WatcherSendFailureClass::Permanent,
            "a snowflake containing 502 must not make Missing Access transient"
        );
        assert_eq!(
            classify_watcher_send_failure_message("discord http 502 bad gateway"),
            WatcherSendFailureClass::Transient
        );
    }

    // -- High 2: sink/standby #2757 preserve arm ------------------------------

    #[test]
    fn a0_edit_fail_fallback_preserves_original() {
        let disposition = edit_fail_fallback_disposition();
        assert_eq!(
            disposition,
            EditFailFallbackDisposition::DeliveredPreserveOriginal
        );
        assert!(
            !disposition.deletes_original(),
            "#2757: a cutover MUST NOT re-introduce the original-msg delete"
        );
    }
}

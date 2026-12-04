use super::policy::{RecoveryPolicy, TriggerKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailboxStallKind {
    Healthy,
    ActiveForegroundStream,
    ExplicitBackgroundWork,
    TmuxAliveRelayDead,
    OrphanPendingToken,
    UnpairedActiveToken,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetectorSignal {
    StreamIdleTimeout,
    Mailbox {
        kind: MailboxStallKind,
        elapsed_secs: u32,
        claimed_turn: bool,
    },
    TurnRateLimit,
    WatchdogUnresponsive,
    TmuxSessionDead,
}

pub fn classify_trigger(
    signal: &DetectorSignal,
    policy: Option<&RecoveryPolicy>,
) -> Option<TriggerKind> {
    let policy = policy.filter(|policy| policy.enabled)?;
    let trigger = match signal {
        DetectorSignal::StreamIdleTimeout => TriggerKind::IdleTimeout,
        DetectorSignal::Mailbox {
            kind,
            elapsed_secs,
            claimed_turn,
        } => {
            if !matches!(
                kind,
                MailboxStallKind::TmuxAliveRelayDead
                    | MailboxStallKind::OrphanPendingToken
                    | MailboxStallKind::UnpairedActiveToken
            ) {
                return None;
            }
            if !*claimed_turn || *elapsed_secs < policy.stall_secs {
                return None;
            }
            TriggerKind::MailboxStall
        }
        DetectorSignal::TurnRateLimit => TriggerKind::RateLimit,
        DetectorSignal::WatchdogUnresponsive | DetectorSignal::TmuxSessionDead => {
            TriggerKind::ProcessDeath
        }
    };
    policy.allows(trigger).then_some(trigger)
}

const TEMPORARY_USAGE_LIMIT_MARKER: &str = "not your usage limit";

/// Match account quota markers in a lowercased provider error.
pub fn has_account_quota_marker(lowercase_message: &str) -> bool {
    // Claude can append "The usage limit has been reached" to this temporary error.
    if lowercase_message.contains(TEMPORARY_USAGE_LIMIT_MARKER) {
        return false;
    }
    [
        "quota exceeded",
        "quota exhausted",
        "exceeded your current quota",
        "insufficient_quota",
        "resource_exhausted",
        "usage limit",
        "you've hit your limit",
        "quota has been exceeded",
    ]
    .iter()
    .any(|marker| lowercase_message.contains(marker))
}

pub fn trigger_from_error_message(message: &str) -> Option<DetectorSignal> {
    let lower = message.to_ascii_lowercase();
    if lower.contains("produced no output for") {
        return Some(DetectorSignal::StreamIdleTimeout);
    }
    if lower
        .split(|c: char| !c.is_ascii_digit())
        .any(|part| part == "429")
        || [
            "rate limit",
            "rate_limit",
            "rate-limit",
            TEMPORARY_USAGE_LIMIT_MARKER,
        ]
        .iter()
        .any(|marker| lower.contains(marker))
        || has_account_quota_marker(&lower)
    {
        return Some(DetectorSignal::TurnRateLimit);
    }
    if lower.contains("unresponsive") {
        return Some(DetectorSignal::WatchdogUnresponsive);
    }
    if lower.contains("tmux") && (lower.contains("dead") || lower.contains("not found")) {
        return Some(DetectorSignal::TmuxSessionDead);
    }
    None
}

pub fn mailbox_kind_from_name(name: &str) -> MailboxStallKind {
    match name {
        "healthy" => MailboxStallKind::Healthy,
        "active_foreground_stream" => MailboxStallKind::ActiveForegroundStream,
        "explicit_background_work" => MailboxStallKind::ExplicitBackgroundWork,
        "tmux_alive_relay_dead" => MailboxStallKind::TmuxAliveRelayDead,
        "orphan_pending_token" => MailboxStallKind::OrphanPendingToken,
        "unpaired_active_token" => MailboxStallKind::UnpairedActiveToken,
        _ => MailboxStallKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn classify_provider_limits_without_generic_quota_false_positives() {
        for error in [
            "HTTP 429 Too Many Requests",
            "rate_limit_error",
            "RESOURCE_EXHAUSTED",
            "You exceeded your current quota",
            "You've hit your limit",
            "usage limit reached",
            "API Error: Server is temporarily limiting requests (not your usage limit) · The usage limit has been reached",
        ] {
            assert_eq!(
                trigger_from_error_message(error),
                Some(DetectorSignal::TurnRateLimit),
                "{error}"
            );
        }
        for error in [
            "HTTP 401 invalid API key",
            "permission denied",
            "could not load quota settings",
            "request id 14290 failed",
            "context window exceeded",
        ] {
            assert_eq!(trigger_from_error_message(error), None, "{error}");
        }
        assert_eq!(
            trigger_from_error_message("AGY produced no output for 180 seconds"),
            Some(DetectorSignal::StreamIdleTimeout)
        );
    }
}

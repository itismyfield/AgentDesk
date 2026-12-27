use super::settled_frontier::SettledFrontier;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextCommandEvidence {
    Unconsumed,
    Consumed,
    ReplierUnknown,
}

pub(in crate::services::discord) fn is_text_command(text: &str) -> bool {
    crate::services::discord::commands::match_text_command(without_leading_mention(text)).is_some()
}

pub(super) fn defer_unrecognized_command(
    frontier: &mut SettledFrontier,
    scan_checkpoint: Option<u64>,
    message_id: u64,
) -> u64 {
    frontier.seal(message_id);
    tracing::warn!(
        message_id,
        "catch-up: own bot identity unavailable; text command deferred"
    );
    frontier.retry_after(scan_checkpoint, message_id)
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

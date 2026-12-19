use super::formatting::PLACEHOLDER_PROBE_MARKER;
mod panel_shape;

pub(in crate::services::discord) fn is_permanent_message_gone_status(status: u16) -> bool {
    matches!(status, 404 | 403 | 410)
}
pub fn is_message_still_placeholder(content: &str) -> bool {
    const SPINNER_FRAMES: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

    let trimmed = content.trim_start();
    if trimmed.is_empty() {
        // Empty / whitespace-only message: nothing user-visible to protect.
        // Treat as still-placeholder so the sweeper proceeds with the abort
        // edit (which gives the user a clearer terminal state).
        return true;
    }

    let mut chars = trimmed.chars();
    if let Some(first) = chars.next() {
        if SPINNER_FRAMES.contains(&first) {
            // Spinner block must be `{spinner}{whitespace}…` to count.
            if chars.next().map(|c| c.is_whitespace()).unwrap_or(false) {
                return true;
            }
        }
    }

    // Authoritative, locale-independent signal: the structured probe marker that
    // `monitor_handoff_header` embeds in every placeholder card.
    if trimmed.contains(PLACEHOLDER_PROBE_MARKER) {
        return true;
    }

    if panel_shape::live_status_panel_shape(trimmed) {
        return true;
    }

    // #3031C — minimal legacy fallback for pre-marker cards still in flight.
    // Matches the card's structural scaffold only (the `> **시작**: <t:…:R>`
    // started-at blockquote + at least one other `> **…**:` field line), so it
    // stays correct regardless of header/footer wording and requires no manual
    // lockstep with `formatting.rs`. First-line header matching is intentionally
    // gone (it caused #2877 false StillPlaceholder classifications).
    let lines = trimmed.lines().collect::<Vec<_>>();
    if panel_shape::legacy_handoff_card_shape(&lines) {
        return true;
    }

    false
}

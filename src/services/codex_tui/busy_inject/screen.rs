use crate::services::codex_tui::input::{
    composer_content, composer_status, strip_ansi_escape_sequences,
};

/// Headers Codex puts over inputs it holds until the running turn ends.
const QUEUE_HEADERS: &[&str] = &[
    "• Queued follow-up inputs",
    "• Messages to be submitted at end of turn",
    "Messages to be submitted after next tool call",
    "• Messages to be submitted after next tool call",
];

pub struct Screen {
    /// A Codex modal or a screen that hides the composer.
    pub modal: bool,
    pub queued: bool,
}

pub fn read(capture: &str) -> Screen {
    let raw: Vec<&str> = capture.lines().collect();
    let plain: Vec<String> = raw
        .iter()
        .map(|line| strip_ansi_escape_sequences(line))
        .collect();
    let modal = composer_status::overlay_or_interactive(&plain);
    let queued = plain.iter().any(|line| {
        QUEUE_HEADERS
            .iter()
            .any(|header| line.trim().starts_with(header))
    });
    Screen { modal, queued }
}

/// Owned delivery ignores editor contents, but Enter must still mean prompt submission.
pub fn delivery_veto(capture: &str) -> Option<super::Veto> {
    let plain = strip_ansi_escape_sequences(capture);
    composer_content::owned_modal(&plain).then_some(super::Veto::Modal)
}

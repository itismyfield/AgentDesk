use crate::services::codex_tui::input::{
    composer_content::Composer, modal::ModalJudge, strip_ansi_escape_sequences,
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

fn queue_row(line: &str) -> bool {
    QUEUE_HEADERS
        .iter()
        .any(|header| line.trim().starts_with(header))
}

pub(in crate::services::codex_tui) fn queued(capture: &str) -> bool {
    capture
        .lines()
        .any(|row| queue_row(&strip_ansi_escape_sequences(row)))
}

pub fn read(capture: &str) -> Screen {
    let plain: Vec<_> = capture.lines().map(strip_ansi_escape_sequences).collect();
    let rows: Vec<_> = plain.iter().map(String::as_str).collect();
    Screen {
        modal: ModalJudge::new(&rows).display(),
        queued: rows.iter().any(|row| queue_row(row)),
    }
}

pub fn delivery_veto(capture: &str) -> Option<super::Veto> {
    Composer::parse(&strip_ansi_escape_sequences(capture))
        .owned_modal()
        .then_some(super::Veto::Modal)
}

pub(crate) fn admit(capture: &str, owned: bool) -> Result<(), super::Veto> {
    let veto = if owned {
        if capture.trim().is_empty() {
            return Err(super::Veto::PaneUnavailable);
        }
        delivery_veto(capture)
    } else {
        read(capture).modal.then_some(super::Veto::Modal)
    };
    veto.map_or(Ok(()), Err)
}

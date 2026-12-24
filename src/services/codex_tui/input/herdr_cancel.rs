use super::strip_ansi_escape_sequences;

const DIALOG_LABELS: &[&str] = &[
    "approval required",
    "allow command",
    "allow this action",
    "confirm to continue",
    "do you trust",
    "trust this folder",
    "sign in",
    "log in",
    "authentication required",
    "update available",
    "update now (runs",
    "skip until next version",
];

const OVERLAY_FOOTERS: &[&str] = &[
    "q close",
    "esc browse prompts",
    "enter select · esc back",
    "enter submit · esc back",
];

pub fn herdr_stop_modal(pane_with_escapes: &str) -> bool {
    let plain = strip_ansi_escape_sequences(pane_with_escapes);
    let mut rows = plain
        .lines()
        .rev()
        .map(str::trim)
        .filter(|row| !row.is_empty());
    let shows = |row: &str, labels: &[&str]| labels.iter().any(|label| row.contains(label));
    rows.clone()
        .take(14)
        .any(|row| shows(&row.to_ascii_lowercase(), DIALOG_LABELS))
        || rows
            .find(|row| !row.starts_with("← for agents"))
            .is_some_and(|row| shows(row, OVERLAY_FOOTERS))
}

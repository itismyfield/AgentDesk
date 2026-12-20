use super::{
    pane_has_codex_interactive_modal_in_pane, recent_codex_active_turn_marker,
    strip_ansi_escape_sequences,
};
pub fn herdr_turn_in_progress(pane_with_escapes: &str) -> bool {
    let plain = strip_ansi_escape_sequences(pane_with_escapes);
    recent_codex_active_turn_marker(&plain).is_some()
        && !pane_has_codex_interactive_modal_in_pane(&plain)
}

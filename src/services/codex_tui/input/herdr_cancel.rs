use super::{Composer, strip_ansi_escape_sequences};

pub fn herdr_turn_in_progress(pane_with_escapes: &str) -> bool {
    let plain = strip_ansi_escape_sequences(pane_with_escapes);
    let pane = Composer::parse(&plain);
    pane.active_marker().is_some() && !pane.modal().ready_header()
}

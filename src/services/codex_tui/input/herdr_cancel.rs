use super::{Composer, strip_ansi_escape_sequences};

pub fn herdr_stop_modal(pane_with_escapes: &str) -> bool {
    let plain = strip_ansi_escape_sequences(pane_with_escapes);
    let pane = Composer::parse(&plain);
    pane.ready_header() || pane.display()
}

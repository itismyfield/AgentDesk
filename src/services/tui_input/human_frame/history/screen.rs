//! Composer ownership uses only pending frames in its session, independently of idle headers.

fn fold(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

pub(super) fn prefix(frame: &str) -> String {
    let folded = fold(frame);
    let header = folded
        .find(']')
        .map_or(0, |end| folded[..=end].chars().count());
    // Include body bytes even for a long display name, rather than matching an author alone.
    folded.chars().take(256.max(header + 1)).collect()
}

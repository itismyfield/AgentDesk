use std::sync::LazyLock;

use regex::Regex;

pub const NO_OUTPUT_ERROR_MARKER: &str = "stream-json-no-output";

pub(crate) fn has_no_output_marker(message: &str, stderr: &str) -> bool {
    static MARKER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!("(?i-u:{NO_OUTPUT_ERROR_MARKER})")).expect("static marker")
    });
    MARKER.is_match(message) || MARKER.is_match(stderr)
}

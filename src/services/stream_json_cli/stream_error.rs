pub const NO_OUTPUT_ERROR_MARKER: &str = "stream-json-no-output";

pub(crate) fn matches_stream_error(message: &str, stderr: &str, rules: &[(&str, bool)]) -> bool {
    let lower = format!("{message}\n{stderr}").to_ascii_lowercase();
    rules
        .iter()
        .find_map(|&(phrase, outcome)| lower.contains(phrase).then_some(outcome))
        .unwrap_or(false)
}

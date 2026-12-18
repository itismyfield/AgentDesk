pub(crate) fn matches_stream_error(message: &str, stderr: &str, rules: &[(&str, bool)]) -> bool {
    let lower = format!("{message}\n{stderr}").to_ascii_lowercase();
    rules
        .iter()
        .find_map(|&(phrase, outcome)| lower.contains(phrase).then_some(outcome))
        .unwrap_or(false)
}

pub fn inline_media_budget_exceeded(message: &str, stderr: &str) -> bool {
    matches_stream_error(
        message,
        stderr,
        &[
            ("total inline media exceeds", false),
            ("request inline media budget exceeded", true),
            ("exceeds remaining inline media budget", true),
        ],
    )
}

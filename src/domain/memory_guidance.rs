pub(crate) const BOUNDARY: (&str, &str) = ("<adk:memory>", "</adk:memory>");

pub(crate) fn legacy_header(line: &str) -> bool {
    matches!(
        line,
        "[Proactive Memory Guidance]" | "[Proactive Memory Guidance — Fallback Mode]"
    )
}

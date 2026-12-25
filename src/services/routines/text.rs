pub(super) fn compact(value: &str, max_chars: usize) -> String {
    let mut chars = value.trim().chars();
    let mut result: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        result.push_str("...");
    }
    result
}

pub(super) fn compact_multiline(value: &str, max_chars: usize) -> String {
    compact(&value.replace('\r', "").replace('\n', " / "), max_chars)
}

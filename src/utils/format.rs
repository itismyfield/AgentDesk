use super::home_path::expand_user_path;

pub fn json_value_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

pub fn is_no_reply_only(text: &str) -> bool {
    let mut tokens = text.split_whitespace().peekable();
    tokens.peek().is_some() && tokens.all(|token| token.eq_ignore_ascii_case("NO_REPLY"))
}

pub fn normalize_line_separators(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace(['\r', '\u{2028}', '\u{2029}'], "\n")
}

pub fn normalize_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

// === UTF-8 safe string slicing utilities ===

/// Byte index를 가장 가까운 char boundary로 내림
pub fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Byte index를 가장 가까운 char boundary로 올림
fn ceil_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// 문자열 뒤에서 max_bytes 이내의 char boundary에서 자름 (앞부분 생략용)
pub fn safe_suffix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let start = s.len() - max_bytes;
    let boundary = ceil_char_boundary(s, start);
    &s[boundary..]
}

/// 문자열 앞에서 max_bytes 이내의 char boundary에서 자름 (뒷부분 생략용)
pub fn safe_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let boundary = floor_char_boundary(s, max_bytes);
    &s[..boundary]
}

/// String::truncate의 안전한 버전
pub fn safe_truncate(s: &mut String, max_bytes: usize) {
    if s.len() > max_bytes {
        let boundary = floor_char_boundary(s, max_bytes);
        s.truncate(boundary);
    }
}

/// 문자열 뒤에서 max_chars 글자 이내로 자르고, 앞에 "…"을 붙인다.
/// Discord 메시지 상태 표시용.
pub fn tail_with_ellipsis(text: &str, max_chars: usize) -> String {
    let char_count = text.chars().count();
    if char_count <= max_chars {
        return text.to_string();
    }

    if max_chars <= 1 {
        return "…".to_string();
    }

    let keep = max_chars.saturating_sub(1);
    let skip = char_count - keep;
    let byte_start = text.char_indices().nth(skip).map(|(i, _)| i).unwrap_or(0);
    format!("…{}", &text[byte_start..])
}

fn has_expandable_tilde_prefix(path: &str) -> bool {
    path == "~" || path.starts_with("~/") || path.starts_with("~\\")
}

/// `~`, `~/...`, `~\...` 경로를 홈 디렉토리로 확장해 문자열로 반환한다.
/// 그 외 경로는 공백을 포함해 원본 문자열을 그대로 보존한다.
pub fn expand_tilde_string(path: &str) -> String {
    if has_expandable_tilde_prefix(path)
        && let Some(expanded) = expand_user_path(path)
    {
        return expanded.to_string_lossy().into_owned();
    }
    path.to_string()
}

/// `~`, `~/...`, `~\...` 경로를 홈 디렉토리로 확장한다.
/// `~user/...` 형태는 확장하지 않고 그대로 반환한다.
pub fn expand_tilde_path(path: &str) -> std::path::PathBuf {
    if has_expandable_tilde_prefix(path)
        && let Some(expanded) = expand_user_path(path)
    {
        return expanded;
    }
    std::path::PathBuf::from(path)
}

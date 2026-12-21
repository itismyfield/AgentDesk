use super::home_path::expand_user_path;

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

pub fn floor_char_boundary(s: &str, index: usize) -> usize {
    s.floor_char_boundary(index)
}

/// 문자열 뒤에서 max_bytes 이내의 char boundary에서 자름 (앞부분 생략용)
pub fn safe_suffix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    &s[s.ceil_char_boundary(s.len() - max_bytes)..]
}

/// 문자열 앞에서 max_bytes 이내의 char boundary에서 자름 (뒷부분 생략용)
pub fn safe_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    &s[..s.floor_char_boundary(max_bytes)]
}

/// String::truncate의 안전한 버전
pub fn safe_truncate(s: &mut String, max_bytes: usize) {
    if s.len() > max_bytes {
        s.truncate(s.floor_char_boundary(max_bytes));
    }
}

/// `~`, `~/...`, `~\...` 경로를 홈 디렉토리로 확장해 문자열로 반환한다.
/// 그 외 경로는 공백을 포함해 원본 문자열을 그대로 보존한다.
pub fn expand_tilde_string(path: &str) -> String {
    expand_tilde_path(path).to_string_lossy().into_owned()
}

/// `~`, `~/...`, `~\...` 경로를 홈 디렉토리로 확장한다.
/// `~user/...` 형태는 확장하지 않고 그대로 반환한다.
pub fn expand_tilde_path(path: &str) -> std::path::PathBuf {
    let tilde = path == "~" || path.starts_with("~/") || path.starts_with("~\\");
    tilde
        .then(|| expand_user_path(path))
        .flatten()
        .unwrap_or_else(|| std::path::PathBuf::from(path))
}

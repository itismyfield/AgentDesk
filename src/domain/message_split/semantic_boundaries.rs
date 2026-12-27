fn line_starts_code_fence(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

fn has_hangul(text: &str) -> bool {
    text.chars()
        .any(|ch| ('\u{ac00}'..='\u{d7a3}').contains(&ch))
}

fn sentence_boundary(before: &str, ch: char, after: &str) -> bool {
    if ch != '.' {
        return matches!(ch, '!' | '?' | '…' | '。' | '！' | '？');
    }
    let previous = before.trim_end().chars().next_back();
    if previous.is_some_and(|ch| ch.is_ascii_digit())
        && after.starts_with(|ch: char| ch.is_ascii_digit())
    {
        return false;
    }
    !previous.is_some_and(|ch| ch.is_ascii_alphanumeric())
        || !extension_join_candidate(before, after)
}

fn common_extension_token(token: &str) -> bool {
    matches!(
        token,
        "bash"
            | "css"
            | "csv"
            | "db"
            | "env"
            | "gif"
            | "html"
            | "jpeg"
            | "jpg"
            | "js"
            | "json"
            | "jsx"
            | "lock"
            | "log"
            | "md"
            | "pdf"
            | "png"
            | "py"
            | "rs"
            | "scss"
            | "sh"
            | "sql"
            | "sqlite"
            | "svg"
            | "toml"
            | "ts"
            | "tsx"
            | "txt"
            | "webp"
            | "xml"
            | "yaml"
            | "yml"
            | "zsh"
    )
}

fn likely_file_stem_token(token: &str) -> bool {
    token
        .chars()
        .any(|ch| ch.is_ascii_digit() || matches!(ch, '_' | '-' | '.'))
        || matches!(
            token.to_ascii_lowercase().as_str(),
            "app"
                | "cargo"
                | "changelog"
                | "client"
                | "config"
                | "defaults"
                | "dockerfile"
                | "index"
                | "lib"
                | "license"
                | "main"
                | "makefile"
                | "mod"
                | "package"
                | "readme"
                | "requirements"
                | "schema"
                | "server"
                | "settings"
                | "test"
                | "tests"
                | "tsconfig"
        )
}

fn extension_join_candidate(before: &str, incoming: &str) -> bool {
    let stem = before
        .rsplit(|ch: char| ch.is_whitespace() || matches!(ch, '`' | '(' | '[' | '{' | '/' | '\\'))
        .next()
        .unwrap_or_default();
    let trimmed = incoming.trim_start();
    let end = trimmed.find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-')));
    let (extension, rest) = trimmed.split_at(end.unwrap_or(trimmed.len()));
    !stem.is_empty()
        && !has_hangul(stem)
        && common_extension_token(extension)
        && (rest.trim().is_empty() || likely_file_stem_token(stem))
}

fn markdown_continuation(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed.starts_with('|')
        || trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("+ ")
        || trimmed.starts_with("> ")
}

pub fn message_split_boundary(
    remaining: &str,
    safe_end: usize,
    starts_in_code_block: bool,
) -> (usize, &'static str) {
    let window = &remaining[..safe_end];
    if let Some(idx) = window.rfind('\n') {
        return (idx, "newline");
    }
    if starts_in_code_block || line_starts_code_fence(window) || markdown_continuation(window) {
        return (safe_end, "hard");
    }
    let mut in_inline_code = false;
    let mut boundary = (safe_end, "hard");
    for (idx, ch) in window.char_indices() {
        let end = idx + ch.len_utf8();
        if ch == '`' {
            in_inline_code = !in_inline_code;
        } else if !in_inline_code && sentence_boundary(&window[..idx], ch, &window[end..]) {
            boundary = (end, "semantic");
        }
    }
    boundary
}

pub fn text_ends_inside_open_code_fence(text: &str) -> bool {
    let fences = text.lines().filter(|line| line_starts_code_fence(line));
    !fences.count().is_multiple_of(2)
}

pub fn semantic_chunk_separator_needed(prefix: &str, incoming: &str) -> bool {
    if incoming.is_empty()
        || incoming.starts_with(char::is_whitespace)
        || incoming.starts_with([')', ']', '}', ',', ';', ':'])
        || markdown_continuation(incoming)
    {
        return false;
    }

    let line = prefix.rsplit('\n').next().unwrap_or_default();
    let Some((idx, last)) = line.char_indices().next_back() else {
        return false;
    };
    sentence_boundary(&line[..idx], last, incoming)
        && !markdown_continuation(line)
        && line.matches('`').count().is_multiple_of(2)
        && !text_ends_inside_open_code_fence(prefix)
}

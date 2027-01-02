use super::*;

fn argument(raw: &str, range: Range<usize>) -> Option<Range<usize>> {
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"^(?:(?:{QUOTED}|`[^`\r\n]*`)(?:\\[^\s'"`;&|)<>]+)?|['"`]?[^\s'"`;&|)<>]+)"#
        ))
        .unwrap()
    });
    let before = &raw[..range.start];
    let key = before.trim_end();
    let value = &raw[range.start..];
    if key.ends_with('=')
        && key.len() < before.len()
        && !key.ends_with(" =")
        && !key.ends_with("\t=")
        && !value.starts_with(['\'', '"', '`'])
        && (value
            .split_whitespace()
            .next()
            .is_some_and(|word| word.contains('='))
            || value[range.len()..].starts_with(" -"))
    {
        return None;
    }
    if value.starts_with(['{', '[']) {
        return Some(range);
    }
    let Some(word) = VALUE.find(value) else {
        return Some(range);
    };
    if word.len() < range.len()
        && (word.as_str().ends_with(['"', '\'']) && !value[word.end()..].starts_with('/')
            || value[word.end()..].starts_with(['"', '\''])
                && value[word.end() + 1..range.len()]
                    .split(char::is_whitespace)
                    .next()
                    .is_some_and(|s| s.contains(['"', '\''])))
    {
        return Some(range);
    }
    Some(range.start..range.start + word.len())
}

fn quote_anchor(raw: &str, start: usize) -> usize {
    let before = &raw[..start];
    if before.ends_with(['\'', '"']) {
        start - 1
    } else {
        before.rfind(['\r', '\n']).map_or(0, |n| n + 1)
    }
}

fn bearer_value(raw: &str, range: Range<usize>, at: &[usize]) -> Option<Range<usize>> {
    let Some(key) = BEARER_PREFIX
        .find(&raw[range.clone()])
        .filter(|m| m.start() == 0)
    else {
        return Some(range);
    };
    if key.as_str().contains(['\r', '\n'])
        && raw[..range.start]
            .rsplit('\n')
            .next()
            .is_some_and(|s| s.trim_start().starts_with('#'))
    {
        return None;
    }
    let value_start = range.start + key.end();
    if raw[value_start..range.end].contains(char::is_whitespace) {
        return Some(value_start..range.end);
    }
    let start = at.partition_point(|&i| i < value_start);
    let mut value_end = None;
    let mut quoted_until = 0;
    for &i in &at[start..] {
        let byte = raw.as_bytes()[i];
        if byte.is_ascii_alphanumeric() || (byte == b'|' && i < quoted_until) {
            value_end = Some(i + 1);
            continue;
        }
        if !b"._~+/=-|".contains(&byte) {
            break;
        }
        let after_quote = raw[..i].ends_with(['\'', '"']);
        if after_quote && value_end == Some(i - 1) {
            break;
        }
        if (byte == b'|' || after_quote) && !raw[..i].ends_with('\\') {
            if balanced_quotes(&raw[quote_anchor(raw, range.start)..i]) {
                break;
            }
            quoted_until = raw[i..].find(['\'', '"']).map_or(raw.len(), |n| i + n);
        }
        value_end = Some(i + 1);
    }
    if let Some(end) = value_end {
        let suffix = &raw[end..range.end.max(end)];
        if !suffix.is_empty() && !suffix.starts_with(['"', '\'', '|', '&', ';', ')', '>', '<']) {
            return Some(at[start]..range.end);
        }
        return Some(at[start]..end);
    }
    (!raw[value_start..].starts_with(['"', '\''])).then_some(value_start..range.end)
}

fn header_value(raw: &str, mut range: Range<usize>) -> Range<usize> {
    let value = &raw[range.clone()];
    if value.starts_with(['"', '\'']) && value.as_bytes().first() == value.as_bytes().last() {
        if let Some(prefix) = BEARER_PREFIX
            .find(value)
            .filter(|m| m.start() == 1 && m.end() + 1 < value.len())
        {
            range.start += prefix.end();
            range.end -= 1;
        }
    } else if let Some(open) = raw[..range.start]
        .rsplit('\n')
        .next()
        .filter(|line| !balanced_quotes(line))
        .and_then(|line| {
            line.rfind(['"', '\''])
                .map(|i| char::from(line.as_bytes()[i]))
        })
        && let Some(end) = value.find(open)
    {
        range.end = range.start + end;
    }
    range
}

pub fn redact_card(raw: &str, invisible: fn(char) -> bool) -> (String, usize, usize) {
    let mut probe = String::with_capacity(raw.len());
    let mut at = Vec::with_capacity(raw.len());
    let mut chars = raw.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '\\' && chars.next_if(|(_, c)| *c == '\n').is_some() {
            continue;
        }
        if matches!(c, '\\' | '\'' | '"') || invisible(c) && !c.is_whitespace() {
            continue;
        }
        probe.push(c);
        at.extend(i..i + c.len_utf8());
    }
    let mut ranges = secret_masks(raw);
    if probe != raw {
        let original = ranges.len();
        for (span, kind) in secret_masks(&probe) {
            let mut range = at[span.start]..at[span.end - 1] + 1;
            let anchor = match kind {
                Mask::UserInfo => range.end - 1,
                _ => range.start,
            };
            if kind != Mask::Secret
                && ranges[..original]
                    .iter()
                    .any(|(r, k)| (*k == kind || *k == Mask::Header) && r.contains(&anchor))
            {
                continue;
            }
            if kind == Mask::Argument && span.start > 0 {
                range.start = at[span.start - 1] + 1;
                let before = &raw[..range.start];
                if before.trim_end().ends_with(['"', '\''])
                    && !before
                        .split_whitespace()
                        .next_back()
                        .is_some_and(|word| word.contains("--"))
                {
                    continue;
                }
            }
            if kind == Mask::Bearer
                && let Some(prefix) = BEARER_PREFIX
                    .find(&probe[span.start..span.end])
                    .filter(|m| m.start() == 0)
            {
                let token_start = at[span.start + prefix.end() - 1] + 1;
                if raw[..token_start].trim_end().ends_with(['"', '\''])
                    && balanced_quotes(&raw[quote_anchor(raw, range.start)..token_start])
                {
                    continue;
                }
            }
            ranges.push((range, kind));
        }
    }
    let mut masks = Vec::new();
    for (mut range, mut kind) in ranges {
        let projected = match kind {
            Mask::Argument => argument(raw, range),
            Mask::Bearer => {
                kind = Mask::Secret;
                bearer_value(raw, range, &at)
            }
            Mask::Header => Some(header_value(raw, range)),
            Mask::Single | Mask::Double if raw[..range.start].ends_with(['\'', '"']) => {
                range.start -= 1;
                kind = Mask::Secret;
                Some(range)
            }
            _ => Some(range),
        };
        if let Some(span) = projected.filter(|r| !r.is_empty()) {
            masks.push((span, kind));
        }
    }
    identity::homes(raw, &mut masks);
    for email in identity::EMAIL_RE.find_iter(raw) {
        if !masks.iter().any(|(r, _)| r.contains(&email.start())) {
            masks.push((email.range(), Mask::Secret));
        }
    }
    let (display, secrets, homes) = render(raw, masks);
    (display.into_owned(), secrets, homes)
}

pub fn balanced_quotes(raw: &str) -> bool {
    open_quote(raw).is_none()
}

pub(super) fn open_quote(raw: &str) -> Option<char> {
    let mut quote = None;
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match (quote, ch) {
            (None | Some('"'), '\\') => {
                chars.next();
            }
            (Some(open), close) if open == close => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            _ => {}
        }
    }
    quote
}

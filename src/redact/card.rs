use super::*;

fn argument_masks(raw: &str, probe: &str, at: &[usize], masks: &mut Masks) {
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"^(?:(?:'[^'\r\n]*'|"[^"\r\n]*"|`[^`\r\n]*`)(?:\\[^\s'"`;&|)<>]+)?|['"`]?[^\s'"`;&|)<>]+)"#).unwrap()
    });
    static AUTH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bauthorization[ \t]*:[ \t]*(?:(?:bearer|basic)[ \t]+)?").unwrap()
    });
    static COOKIE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(?:set-)?cookie[ \t]*:[ \t]*").unwrap());
    let mut argument = |key: regex::Match<'_>, userpass: bool| {
        let name = key.as_str().trim_end();
        let after_name = at[key.start() + name.len() - 1] + 1;
        let mut start = at[key.end() - 1] + 1;
        let quoted = |i: usize| raw[i..].starts_with(['\'', '"', '`']);
        if name.ends_with(['=', ':']) && quoted(after_name) {
            start = after_name;
        } else if name.ends_with('=')
            && start > after_name
            && !name.ends_with(" =")
            && !name.ends_with("\t=")
            && !quoted(start)
        {
            return;
        }
        let Some(value) = VALUE.find(&raw[start..]) else {
            return;
        };
        if !userpass || value.as_str().contains(':') {
            masks.push((start..start + value.len(), Mask::Secret));
        }
    };
    for rule in [
        &*ASSIGNMENTS,
        &SPACED.key,
        &ENV_VALUE.key,
        &FLAGS.key,
        &POSITIONAL.key,
        &*AUTH,
    ] {
        for key in rule.find_iter(probe) {
            if !identifier(key.as_str()) {
                argument(key, false);
            }
        }
    }
    short_options(probe, |key| argument(key, false));
    for key in headers::curl_cookie_options(probe) {
        argument(key, false);
    }
    for key in USERPASS.key.find_iter(probe) {
        argument(key, true);
    }
    for key in QUERY.captures_iter(probe) {
        argument(key.get(1).unwrap(), false);
    }
    for cap in USERINFO.captures_iter(raw) {
        if let Some(value) = cap.get(2).filter(|m| !m.is_empty()) {
            masks.push((value.range(), Mask::Secret));
        }
    }
    for key in COOKIE.find_iter(raw) {
        let quote = raw[..key.start()]
            .chars()
            .next_back()
            .filter(|&c| matches!(c, '\'' | '"'));
        let value = raw[key.end()..]
            .split(|c| matches!(c, '\r' | '\n') || Some(c) == quote)
            .next()
            .unwrap();
        if !value.is_empty() {
            masks.push((key.end()..key.end() + value.len(), Mask::Secret));
        }
    }
}

pub fn redact_card(raw: &str, invisible: fn(char) -> bool) -> (String, usize, usize) {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)-----BEGIN [a-z0-9 ]+-----(?:(?:\r?\n[a-z0-9+/=]+)+\r?\n-----END [a-z0-9 ]+-----|(?:\r?\n[a-z0-9+/=]{8,}\r?$)+)").unwrap()
    });
    static WORDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[a-zA-Z0-9_.+-]+(?:@[a-zA-Z0-9.-]+)?").unwrap());
    let mut masks = Vec::new();
    identity::homes(raw, &mut masks);
    opaque(raw, &mut masks);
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
    registered_values(raw, &mut masks);
    let mut normalized = Vec::new();
    registered_values(&probe, &mut normalized);
    masks.extend(
        normalized
            .into_iter()
            .map(|(r, kind)| (at[r.start]..at[r.end - 1] + 1, kind)),
    );
    let original = |m: regex::Match<'_>| at[m.start()]..at[m.end() - 1] + 1;
    for block in BLOCK.find_iter(&probe) {
        masks.push((original(block), Mask::Secret));
    }
    for key in BEARER_PREFIX.find_iter(raw) {
        if key.as_str().contains(['\r', '\n']) {
            continue;
        }
        let mut tail = &raw[key.end()..];
        while let Some(line) = tail.strip_prefix("\\\n") {
            tail = line.trim_start_matches([' ', '\t']);
        }
        let start = at.partition_point(|&i| i < raw.len() - tail.len());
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
                let before = &raw[..key.start()];
                let from = if before.ends_with(['\'', '"']) {
                    key.start() - 1
                } else {
                    before.rfind(['\r', '\n']).map_or(0, |n| n + 1)
                };
                if balanced_quotes(&raw[from..i]) {
                    break;
                }
                quoted_until = raw[i..].find(['\'', '"']).map_or(raw.len(), |n| i + n);
            }
            value_end = Some(i + 1);
        }
        if let Some(end) = value_end {
            masks.push((at[start]..end, Mask::Secret));
        }
    }
    prefixes(raw, &mut masks);
    argument_masks(raw, &probe, &at, &mut masks);
    for word in WORDS.find_iter(&probe) {
        let s = word.as_str();
        let range = original(word);
        if s.contains('@') && masks.iter().any(|(r, _)| r.contains(&range.start)) {
            continue;
        }
        if has_token_prefix(s) || embeds_token(s) || identity::EMAIL_RE.is_match(s) {
            masks.push((range, Mask::Secret));
        }
    }
    let (display, secrets, homes) = render(raw, masks);
    (display.into_owned(), secrets, homes)
}

pub fn balanced_quotes(raw: &str) -> bool {
    let mut quote = None;
    for ch in raw.chars() {
        match (quote, ch) {
            (Some(open), close) if open == close => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            _ => {}
        }
    }
    quote.is_none()
}

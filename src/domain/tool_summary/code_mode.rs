use super::*;

#[derive(PartialEq)]
enum Token {
    Word(String),
    String(String),
    Mark(char),
}

// Only literal tool calls are inspected. No JavaScript is evaluated or interpolated.
pub(super) fn summary(source: &str, cwd: Option<&str>) -> Option<String> {
    let tokens = tokens(source)?;
    let mut calls = Vec::new();
    for at in 0..tokens.len().saturating_sub(4) {
        let [
            Token::Word(receiver),
            Token::Mark('.'),
            Token::Word(name),
            Token::Mark('('),
        ] = &tokens[at..at + 4]
        else {
            continue;
        };
        if receiver != "tools" || at > 0 && tokens[at - 1] == Token::Mark('.') {
            continue;
        }
        let Some((input, end)) = object(&tokens, at + 4) else {
            continue;
        };
        if tokens.get(end) != Some(&Token::Mark(')')) || tool_key(name) == "exec" {
            continue;
        }
        let label = class(name).replace('_', "\\_");
        let detail = safe_tool_summary(name, &input.to_string(), cwd);
        calls.push((label, detail));
    }
    let (label, detail) = calls.first()?;
    let preferred = leading_description(source);
    let mut out = match preferred.as_ref().or(detail.as_ref()) {
        Some(detail) => format!("{label} · {detail}"),
        None => label.clone(),
    };
    for (label, _) in calls.iter().skip(1).take(2) {
        out.push_str(&format!(" · {label}"));
    }
    if calls.len() > 3 {
        out.push_str(&format!(" · +{}", calls.len() - 3));
    }
    Some(out)
}

fn leading_description(source: &str) -> Option<String> {
    let lines = source.lines().map(str::trim).filter(|l| !l.is_empty());
    let mut comments = lines.map_while(|l| l.strip_prefix("//").map(str::trim));
    description_text(comments.find(|c| !c.starts_with("@exec:"))?, true)
}

fn shell_words(line: &str) -> impl Iterator<Item = &str> {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"{WORD}|&&|\S")).expect("shell command and separators")
    });
    WORDS
        .find_iter(line)
        .take_while(move |m| !line[m.end()..].starts_with(['\\', '\'', '"']))
        .map(|m| m.as_str())
}

fn shell_executable<'a>(
    words: &mut impl Iterator<Item = &'a str>,
    base: &mut std::path::PathBuf,
) -> Option<&'a str> {
    loop {
        match words.next()? {
            w if shell_assignment_key(w).is_some() && !w.contains("$(") && !w.contains('`') => (),
            "cd" => {
                base.push(words.next()?.trim_matches(['\'', '"']));
                words.next().filter(|w| matches!(*w, "&&" | ";"))?;
            }
            w if CARD_EXECUTABLES.contains(&w) => return Some(w),
            _ => return None,
        }
    }
}

pub(super) fn first_executable(raw: &str) -> Option<String> {
    let line = raw.lines().next()?;
    if sensitive_shell(line) {
        return None;
    }
    shell_executable(&mut shell_words(line), &mut std::path::PathBuf::new()).map(str::to_owned)
}

pub(super) fn shell_target(masked: &str, cwd: Option<&str>) -> Option<(String, String)> {
    let mut words = shell_words(masked);
    let mut base = std::path::PathBuf::from(cwd.unwrap_or_default());
    let executable = shell_executable(&mut words, &mut base)?;
    let mut label = executable.to_string();
    let subcommand = matches!(executable, "cargo" | "gh" | "git" | "npm");
    let mut head = subcommand || matches!(executable, "rg" | "grep" | "sed");
    let mut target = None;
    while let Some(word) = words.next() {
        if matches!(word, ";" | "&&" | "&" | "|" | "<" | ">") || word.starts_with('#') {
            break;
        }
        if matches!(
            word,
            "-C" | "-g" | "--glob" | "--max-columns" | "--max-filesize" | "--ignore-file"
        ) {
            let value = words.next()?;
            if word == "-C" && executable == "git" {
                base.push(value.trim_matches(['\'', '"']));
            }
        } else if !word.starts_with('-') {
            let word = word.trim_matches(['\'', '"']);
            match (std::mem::take(&mut head), subcommand) {
                (true, true) if word.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') => {
                    label = format!("{label} {word}")
                }
                (true, true) => return None,
                (true, false) => (),
                (false, _) => target = Some(word),
            }
        }
    }
    let path = path_summary(target?, base.to_str().filter(|s| !s.is_empty()), sanitized)?;
    Some((label, path))
}

fn tokens(source: &str) -> Option<Vec<Token>> {
    let mut chars = source.chars().peekable();
    let mut out = Vec::new();
    while let Some(ch) = chars.next() {
        match ch {
            ch if ch.is_whitespace() => {}
            '/' => match chars.next()? {
                '/' => {
                    for ch in chars.by_ref() {
                        if ch == '\n' {
                            break;
                        }
                    }
                }
                '*' => {
                    let mut closed = false;
                    while let Some(ch) = chars.next() {
                        if ch == '*' && chars.peek() == Some(&'/') {
                            chars.next();
                            closed = true;
                            break;
                        }
                    }
                    if !closed {
                        return None;
                    }
                }
                _ => return None,
            },
            '\'' | '"' | '`' => {
                let mut value = String::new();
                let mut closed = false;
                while let Some(next) = chars.next() {
                    if next == ch {
                        closed = true;
                        break;
                    }
                    if ch == '`' && next == '$' && chars.peek() == Some(&'{') {
                        return None;
                    }
                    value.push(if next == '\\' {
                        match chars.next()? {
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            escaped @ ('\\' | '\'' | '"' | '`' | '/') => escaped,
                            _ => return None,
                        }
                    } else {
                        next
                    });
                }
                if !closed {
                    return None;
                }
                out.push(Token::String(value));
            }
            ch if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$') => {
                let mut word = ch.to_string();
                while chars
                    .peek()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$'))
                {
                    word.push(chars.next()?);
                }
                out.push(Token::Word(word));
            }
            ch => out.push(Token::Mark(ch)),
        }
    }
    Some(out)
}

fn object(tokens: &[Token], mut at: usize) -> Option<(Value, usize)> {
    if tokens.get(at) != Some(&Token::Mark('{')) {
        return None;
    }
    at += 1;
    let mut map = serde_json::Map::new();
    while tokens.get(at) != Some(&Token::Mark('}')) {
        let key = match tokens.get(at)? {
            Token::Word(key) | Token::String(key) => key,
            _ => return None,
        };
        if tokens.get(at + 1) != Some(&Token::Mark(':')) {
            return None;
        }
        let value = match tokens.get(at + 2)? {
            Token::String(value) => Value::String(value.clone()),
            Token::Word(value) => serde_json::from_str(value).ok()?,
            _ => return None,
        };
        if map.insert(key.clone(), value).is_some() {
            return None;
        }
        at += 3;
        match tokens.get(at)? {
            Token::Mark(',') => at += 1,
            Token::Mark('}') => {}
            _ => return None,
        }
    }
    Some((Value::Object(map), at + 1))
}

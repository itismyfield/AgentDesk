use super::*;
use std::{iter::Peekable, str::Chars};

#[derive(PartialEq)]
enum Token {
    Word(String),
    String(String),
    Partial(String),
    Mark(char),
}

pub(super) fn summary(source: &str, cwd: Option<&str>) -> Option<String> {
    let tokens = tokens(source);
    let calls: Vec<_> = calls(&tokens)
        .map(|(name, input)| {
            let label = class(name).replace('_', "\\_");
            (label, safe_tool_summary(name, &input.to_string(), cwd))
        })
        .collect();
    let preferred = leading_description(source);
    let Some((label, detail)) = calls.first() else {
        return preferred
            .filter(|_| !tokens.is_empty())
            .or_else(|| literal_executable(&tokens));
    };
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

fn calls(tokens: &[Token]) -> impl Iterator<Item = (&str, Value)> {
    (0..tokens.len().saturating_sub(4)).filter_map(move |at| {
        let [
            Token::Word(receiver),
            Token::Mark('.'),
            Token::Word(name),
            Token::Mark('('),
        ] = &tokens[at..at + 4]
        else {
            return None;
        };
        if receiver != "tools" || at > 0 && tokens[at - 1] == Token::Mark('.') {
            return None;
        }
        let (input, end) = object(tokens, at + 4)?;
        (tokens.get(end) == Some(&Token::Mark(')')) && tool_key(name) != "exec")
            .then_some((name.as_str(), input))
    })
}

pub(crate) fn viewed_images(source: &str) -> Vec<String> {
    calls(&tokens(source))
        .filter(|(name, _)| *name == "view_image")
        .filter_map(|(_, input)| input["path"].as_str().map(str::to_owned))
        .collect()
}

fn literal_executable(tokens: &[Token]) -> Option<String> {
    tokens.iter().enumerate().find_map(|(at, token)| {
        let (Token::String(value) | Token::Partial(value)) = token else {
            return None;
        };
        let printed = matches!(
            &tokens[..at],
            [.., Token::Word(name), Token::Mark('(')] if name == "text"
        );
        first_executable(value.trim_start()).filter(|_| !printed)
    })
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

fn tokens(source: &str) -> Vec<Token> {
    let mut chars = source.chars().peekable();
    std::iter::from_fn(|| next_token(&mut chars)).collect()
}

fn next_token(chars: &mut Peekable<Chars<'_>>) -> Option<Token> {
    loop {
        match chars.next()? {
            ch if ch.is_whitespace() => {}
            '/' => match chars.next()? {
                '/' => {
                    chars.find(|ch| *ch == '\n')?;
                }
                '*' => while chars.next()? != '*' || chars.next_if_eq(&'/').is_none() {},
                _ => return None,
            },
            quote @ ('\'' | '"' | '`') => return literal(chars, quote),
            ch if word_char(&ch) => {
                let mut word = ch.to_string();
                while let Some(ch) = chars.next_if(word_char) {
                    word.push(ch);
                }
                return Some(Token::Word(word));
            }
            ch => return Some(Token::Mark(ch)),
        }
    }
}

fn word_char(ch: &char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '$')
}

fn literal(chars: &mut Peekable<Chars<'_>>, quote: char) -> Option<Token> {
    let mut value = String::new();
    let mut exact = true;
    loop {
        match chars.next()? {
            ch if ch == quote => break,
            '$' if quote == '`' && chars.next_if_eq(&'{').is_some() => {
                exact = false;
                value.push_str("${}");
                let mut depth = 1;
                while depth > 0 {
                    match chars.next()? {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                }
            }
            '\\' => match chars.next()? {
                'n' => value.push('\n'),
                'r' => value.push('\r'),
                't' => value.push('\t'),
                escaped @ ('\\' | '\'' | '"' | '`' | '/') => value.push(escaped),
                unknown => {
                    exact = false;
                    value.extend(['\\', unknown]);
                }
            },
            ch => value.push(ch),
        }
    }
    Some(if exact {
        Token::String(value)
    } else {
        Token::Partial(value)
    })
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

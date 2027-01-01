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
    let mut out = first_call(label, preferred.as_deref().or(detail.as_deref()));
    for (label, _) in calls.iter().skip(1).take(2) {
        out.push_str(&format!(" · {label}"));
    }
    if calls.len() > 3 {
        out.push_str(&format!(" · +{}", calls.len() - 3));
    }
    Some(out)
}

fn first_call(label: &str, detail: Option<&str>) -> String {
    detail.map_or_else(|| label.to_owned(), |text| format!("{label} · {text}"))
}

pub(crate) fn is_script_command(id: &str) -> bool {
    id.starts_with("exec-")
}

pub(super) fn command(raw: &str, cwd: Option<&str>) -> String {
    first_call("Bash", shell_text(raw, cwd).as_deref())
}

fn calls(tokens: &[Token]) -> impl Iterator<Item = (&str, Value)> {
    (0..tokens.len()).filter_map(move |at| call_at(tokens, at))
}

fn call_at(tokens: &[Token], at: usize) -> Option<(&str, Value)> {
    let [
        Token::Word(receiver),
        Token::Mark('.'),
        Token::Word(name),
        Token::Mark('('),
    ] = tokens.get(at..at + 4)?
    else {
        return None;
    };
    if receiver != "tools" || is_member(tokens, at) {
        return None;
    }
    let (input, end) = object(tokens, at + 4)?;
    (tokens.get(end) == Some(&Token::Mark(')')) && tool_key(name) != "exec")
        .then_some((name.as_str(), input))
}

fn is_member(tokens: &[Token], at: usize) -> bool {
    at > 0 && tokens[at - 1] == Token::Mark('.')
}

#[derive(Clone)]
pub(crate) enum ShownUploads {
    Private,
    All,
    Each(Vec<bool>),
}

pub(crate) fn shown_uploads(
    source: &str,
    is_upload: impl Fn(&str) -> bool,
    is_private: impl Fn(&str) -> bool,
) -> Option<ShownUploads> {
    let mut chars = source.chars().peekable();
    let tokens: Vec<_> = std::iter::from_fn(|| next_token(&mut chars)).collect();
    let fully_read = chars.peek().is_none();
    let literal = calls(&tokens).filter_map(|call| viewed_path(&call).map(str::to_owned));
    let named = NAMED_VIEW.captures_iter(source);
    let named = named.filter_map(|view| constant_path(source, &view[1]));
    let (mut views, mut uploads) = (0, 0);
    for path in literal.chain(named) {
        if is_private(&path) {
            return Some(ShownUploads::Private);
        }
        views += 1;
        uploads += usize::from(is_upload(&path));
    }
    if mentions(source, "view_image") != views {
        return Some(ShownUploads::Private);
    }
    let image_sources = tokens
        .iter()
        .filter(|token| matches!(token, Token::Word(word) if word == "tools" || word == "load"))
        .count();
    if uploads == 0 {
        return None;
    }
    if fully_read && uploads == image_sources {
        return Some(ShownUploads::All);
    }
    let shown = (0..tokens.len()).filter(|&at| {
        matches!(&tokens[at..], [Token::Word(name), Token::Mark('('), ..] if name == "image")
            && !is_member(&tokens, at)
    });
    let each = shown.map(|at| shown_path(&tokens, at + 2).is_some_and(|path| is_upload(&path)));
    Some(ShownUploads::Each(each.collect()))
}

static NAMED_VIEW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\btools\.view_image\(\s*\{\s*(?:path\s*:\s*)?(\w+)\s*,?\s*\}\s*\)")
        .expect("view_image call with a named path")
});

fn mentions(source: &str, name: &str) -> usize {
    let words = source.split(|ch| !word_char(&ch));
    words.filter(|word| *word == name).count()
}

fn constant_path(source: &str, name: &str) -> Option<String> {
    let declared = Regex::new(&format!(r"\bconst\s+{name}\s*=")).ok()?;
    let mut value = source[declared.find(source)?.end()..].chars().peekable();
    let Token::String(path) = next_token(&mut value)? else {
        return None;
    };
    let views = NAMED_VIEW.captures_iter(source);
    let uses = 1 + views.filter(|view| &view[1] == name).count();
    let only_viewed = mentions(&source.replacen(&path, " ", 1), name) == uses;
    (only_viewed && next_token(&mut value)? == Token::Mark(';')).then_some(path)
}

fn viewed_path<'a>((name, input): &'a (&str, Value)) -> Option<&'a str> {
    input["path"].as_str().filter(|_| *name == "view_image")
}

fn shown_path(tokens: &[Token], argument: usize) -> Option<String> {
    let value = |mut at: usize| {
        while matches!(tokens.get(at)?, Token::Mark('('))
            || matches!(&tokens[at], Token::Word(word) if word == "await")
        {
            at += 1;
        }
        viewed_path(&call_at(tokens, at)?).map(str::to_owned)
    };
    if let Some(path) = value(argument) {
        return Some(path);
    }
    let [variable @ Token::Word(_), Token::Mark(')' | ',' | '.'), ..] = tokens.get(argument..)?
    else {
        return None;
    };
    value(sole_assignment(tokens, variable)? + 2)
}

fn sole_assignment(tokens: &[Token], variable: &Token) -> Option<usize> {
    let mut assigned = (0..tokens.len()).filter(|&at| {
        tokens[at] == *variable
            && tokens.get(at + 1) == Some(&Token::Mark('='))
            && !is_member(tokens, at)
    });
    assigned.next().filter(|_| assigned.next().is_none())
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

fn leading_word<'a>(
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
            w => return Some(w),
        }
    }
}

fn shell_executable<'a>(
    words: &mut impl Iterator<Item = &'a str>,
    base: &mut std::path::PathBuf,
) -> Option<&'a str> {
    leading_word(words, base).filter(|word| CARD_EXECUTABLES.contains(word))
}

pub fn program_name(raw: &str) -> Option<String> {
    let line = raw.lines().next().filter(|line| !sensitive_shell(line))?;
    let line = line.replace('\\', "/");
    let word = leading_word(&mut shell_words(&line), &mut std::path::PathBuf::new())?;
    let name = word.trim_matches(['\'', '"']).rsplit('/').next()?;
    CARD_EXECUTABLES.contains(&name).then(|| name.to_owned())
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

pub(super) fn literal_patches(source: &str, mut add: impl FnMut(&str)) {
    use Token::{Mark, String as Literal, Word};
    let tokens = tokens(source);
    if tokens.iter().any(|t| matches!(t, Word(w) if matches!(w.as_str(), "if" | "catch" | "function" | "switch" | "for" | "while")))
        || tokens.windows(2).any(|pair| matches!(pair, [Mark('='), Mark('>')] | [Mark('&'), Mark('&')] | [Mark('|'), Mark('|')] | [Mark('?'), _]))
    {
        return;
    }
    for (at, call) in tokens.windows(7).enumerate().rev() {
        if let [
            Word(wait),
            Word(tools),
            Mark('.'),
            Word(name),
            Mark('('),
            argument,
            Mark(')'),
        ] = call
            && wait == "await"
            && tools == "tools"
            && name == "apply_patch"
        {
            match argument {
                Literal(patch) => add(patch),
                Word(_) => {
                    if let Some(i) = sole_assignment(&tokens, argument)
                        && i > 0
                        && i + 3 <= at
                        && matches!(&tokens[i - 1], Word(kind) if kind == "const")
                        && let Literal(patch) = &tokens[i + 2]
                        && (i + 3 == at || tokens[i + 3] == Mark(';'))
                    {
                        add(patch);
                    }
                }
                _ => {}
            }
        }
    }
}

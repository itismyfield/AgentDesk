use crate::domain::tool_text::{CardChanges, invisible};
use crate::utils::redact::ESCAPE_END;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub(crate) mod code_mode;
pub use code_mode::program_name;
#[cfg(test)]
mod redact_boundary_tests;

pub(crate) fn tool_key(name: &str) -> String {
    name.trim()
        .strip_prefix("functions.")
        .unwrap_or(name.trim())
        .to_ascii_lowercase()
}

pub fn class(name: &str) -> String {
    let key = tool_key(name);
    if key.starts_with("mcp__") || key == "call_mcp_tool" {
        return "MCP".into();
    }
    match key.as_str() {
        "bash" | "shell" | "shell_command" | "command_execution" | "exec" | "exec_command"
        | "run_cmd" | "run_command" => "Bash",
        "read" | "read_file" | "read_text_file" => "Read",
        "edit" | "multiedit" | "multi_edit" | "notebookedit" | "apply_patch" | "edit_file" => {
            "Edit"
        }
        "write" | "write_file" => "Write",
        "grep" | "rg" | "search_files" => "Grep",
        "glob" | "find_files" => "Glob",
        "task" | "agent" | "spawn_agent" | "collaboration.spawn_agent" => "Task",
        "webfetch" | "web_fetch" => "WebFetch",
        "websearch" | "web_search" | "search_web" => "WebSearch",
        _ => {
            if name.is_empty()
                || !name
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | ':'))
                || name.split(['.', ':']).any(|part| {
                    std::iter::once(part)
                        .chain(part.match_indices('_').map(|(at, _)| &part[at + 1..]))
                        .any(|suffix| redact_token_prefixes(suffix).starts_with("***"))
                })
                || crate::utils::redact::contains_registered_secret(name)
            {
                return "Tool".into();
            }
            return name
                .strip_prefix("functions.")
                .unwrap_or(name)
                .chars()
                .take(40)
                .collect();
        }
    }
    .into()
}

fn field<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(Value::as_str))
}

const WORD: &str = r#"(?:'[^']*'|"[^"]*"|[^\s'"\\;&|<>])+"#;

static SHELL_WORDS: LazyLock<Regex> = LazyLock::new(|| Regex::new(WORD).expect("shell words"));

fn credential_command(input: &str) -> bool {
    credential_command_mode(input, true)
}

fn credential_command_mode(input: &str, strict: bool) -> bool {
    static TOKENS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?:'[^']*'|"[^"]*"|[^\s'"\\;&|<>()])+|[;&|()\r\n]"#).expect("command words")
    });
    if input
        .replace(['\'', '"'], "")
        .to_ascii_lowercase()
        .contains("--password-stdin")
    {
        return true;
    }
    let words: Vec<_> = TOKENS
        .find_iter(input)
        .filter(|word| {
            strict
                || word.as_str() != "("
                || !input[..word.start()]
                    .trim_end_matches(|c: char| c.is_alphanumeric() || c == '_')
                    .ends_with('.')
        })
        .map(|word| word.as_str())
        .collect();
    let (mut command, mut wrapper, mut skip_argument) = (true, false, false);
    for (index, raw_word) in words.iter().enumerate() {
        if matches!(*raw_word, ";" | "&" | "|" | "(" | ")" | "\r" | "\n") {
            (command, wrapper, skip_argument) = (true, false, false);
            continue;
        }
        if skip_argument {
            if raw_word.trim_matches(['\'', '"']).starts_with('-') {
                return true;
            }
            skip_argument = false;
            continue;
        }
        if !command {
            continue;
        }
        let word = raw_word.replace(['\'', '"'], "").to_ascii_lowercase();
        if shell_assignment_key(&word).is_some()
            || (*raw_word == "Bash" && index > 0 && words[index - 1] == "└")
            || matches!(
                word.as_str(),
                "-" | "└" | "▶" | "✓" | "✗" | "?" | "]" | "[x]"
            )
        {
            continue;
        }
        if word.starts_with(['$', '\u{e002}']) {
            return true;
        }
        if word.contains(char::is_whitespace) {
            if strict || wrapper || credential_command_mode(&word, false) {
                return true;
            }
            command = false;
            continue;
        }
        let executable = word.rsplit('/').next().unwrap_or(&word);
        if executable == "timeout"
            && !words.get(index + 1).is_some_and(|duration| {
                duration.starts_with(|c: char| c.is_ascii_digit())
                    && duration
                        .chars()
                        .all(|c| c.is_ascii_digit() || ".smhd".contains(c))
            })
        {
            return true;
        }
        if matches!(executable, "timeout" | "ssh") {
            skip_argument = true;
            wrapper = true;
            continue;
        }
        if executable == "command" && words.get(index + 1) == Some(&"-v") {
            command = false;
            continue;
        }
        if matches!(
            executable,
            "sudo" | "env" | "command" | "exec" | "nohup" | "time" | "doas"
        ) {
            wrapper = true;
            continue;
        }
        if word.starts_with('-') {
            if wrapper && word == "--" {
                continue;
            }
            if strict || wrapper {
                return true;
            }
            command = false;
            continue;
        }
        if matches!(
            executable,
            "sshpass"
                | "htpasswd"
                | "redis-cli"
                | "mysql"
                | "mysqladmin"
                | "psql"
                | "op"
                | "vault"
                | "mongo"
                | "mongosh"
        ) || (matches!(executable, "sh" | "bash" | "zsh" | "dash")
            && words
                .get(index + 1)
                .is_some_and(|next| next.starts_with('-')))
            || words.get(index + 1).is_some_and(|next| {
                let next = next.replace(['\'', '"'], "").to_ascii_lowercase();
                matches!(
                    (executable, next.as_str()),
                    ("docker" | "podman", "login") | ("gh", "auth") | ("aws", "configure")
                )
            })
        {
            return true;
        }
        command = false;
    }
    false
}

const LIST_MARKER: &str = r"(?:[-*+•└▶✓✗?]|\[[ xX✓-]\]|\d+[.)])";

fn credential_executable_line(line: &str) -> bool {
    static MARKERS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"^\s*(?:{LIST_MARKER}(?:\s+|$))*")).expect("leading list markers")
    });
    let stripped = MARKERS.replace(line, "");
    credential_command_mode(&stripped, false) && shell_masked(&stripped, 0).is_none()
}

fn short_reference(reference: &str) -> bool {
    reference.trim_matches(['$', '{', '}']).len() <= 31
}

const ENV_KEY: &str = r#"\b[a-z0-9_]*(?:pass|pwd|auth|cred)[a-z0-9_]*['"]?[ \t]*=[ \t]*"#;
static CREDENTIAL_ENV_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){ENV_KEY}")).expect("credential environment names"));

fn mask_assigned_words<'a>(input: &'a str, key: &Regex) -> std::borrow::Cow<'a, str> {
    SHELL_WORDS.replace_all(input, |captures: &regex::Captures<'_>| {
        let word = &captures[0];
        if key.find(word).is_some_and(|key| key.end() < word.len()) {
            "***".to_string()
        } else {
            word.to_string()
        }
    })
}

fn redact_userpass(input: &str) -> String {
    static USERPASS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)((?:^|[\s;&|])(?:-u[ \t]*|--user(?:[ \t]*=[ \t]*|[ \t]+)))({WORD})"
        ))
        .expect("user password arguments")
    });
    USERPASS
        .replace_all(input, |captures: &regex::Captures<'_>| {
            if captures[2].contains(':') {
                format!("{}***", &captures[1])
            } else {
                captures[0].to_string()
            }
        })
        .into_owned()
}

fn redact_env(input: &str) -> String {
    static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)({ENV_KEY})({WORD})"))
            .expect("credential environment assignments")
    });
    let masked = mask_assigned_words(input, &CREDENTIAL_ENV_KEY);
    ASSIGNMENT.replace_all(&masked, "${1}***").into_owned()
}

fn redact_prose(input: &str) -> String {
    static PROSE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)((?:\b(?:password|passwd|secret|token|passphrase)\b(?:[ \t]+|[ \t]*[:=][ \t]*)|\b(?:pw|api[ _-]?key)\b(?:[ \t]*[:=][ \t]*|[ \t]+(?:is|was)\b[ \t]*)|비밀번호[ \t]*(?:는|은|[:=])[ \t]*)(?:(?:is\b|was\b|[:=])[ \t]*)*)({WORD})"
        ))
        .expect("credential prose")
    });
    PROSE.replace_all(input, "${1}***").into_owned()
}

fn redact_extra_tokens(input: &str) -> String {
    static EXTRA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:(?:glpat-|glptt-|npm_|pypi-|hf_|xapp-|xox[ar]-|shpat_)[a-z0-9_-]+|SG\.[a-z0-9_-]+(?:\.[a-z0-9_-]+)*)").expect("additional token prefixes")
    });
    EXTRA.replace_all(input, "***").into_owned()
}

fn suppress_links(input: &str) -> String {
    input.replace("://", ":/\u{200b}/")
}

fn redact_credentials(input: &str) -> String {
    static ASSIGNED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:password|passwd|token|secret|[a-z0-9_-]+[_-]key|api[_-]?key|private[_-]?key)['"]?[ \t]*[:=][ \t]*"#).expect("assigned credential word")
    });
    static FLAGS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)((?:^|[\s;&|])(?:--(?:password|passwd|token|api[_-]?key|secret|client[_-]secret)(?:[ \t]*=[ \t]*|[ \t]+)|-p))({WORD})"
        )).expect("credential flags")
    });
    static ASSIGNMENTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?i)(\b(?:[a-z0-9_-]*(?:password|passwd|token|secret)[a-z0-9_-]*|[a-z0-9_-]+[_-]key|api[_-]?key|private[_-]?key)['"]?[ \t]*[:=][ \t]*)({WORD})"#
        )).expect("credential assignments")
    });
    static POSITIONAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)(\b(?:sshpass[ \t]+-p|redis-cli[ \t]+-a|htpasswd[ \t]+-b[ \t]+{WORD}[ \t]+{WORD})[ \t]+)({WORD})"
        ))
        .expect("credential argument values")
    });
    static SPACED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)(\b[a-z0-9_]*(?:_authToken|secret_access_key)[ \t]+)({WORD})"
        ))
        .expect("spaced credential keys")
    });
    static BARE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)(\b(?:password|passwd|token|api[_-]?key|secret|bearer|basic)[ \t]+)({WORD})"
        ))
        .expect("credential words")
    });
    let masked = mask_assigned_words(input, &ASSIGNED);
    let masked = crate::utils::redact::redact_sensitive_headers(&masked, "***");
    let masked = FLAGS.replace_all(&masked, "${1}***");
    let masked = ASSIGNMENTS.replace_all(&masked, "${1}***");
    let masked = POSITIONAL.replace_all(&masked, "${1}***");
    let masked = SPACED.replace_all(&masked, "${1}***");
    BARE.replace_all(&masked, "${1}***").into_owned()
}

fn redact_urls(input: &str) -> String {
    static USERINFO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)([a-z][a-z0-9+.-]*://)[^\s/'"<>]*@"#).expect("URL userinfo")
    });
    static QUERY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)([?&](?:x-amz-[a-z0-9-]+|sig(?:nature)?|token|api[_-]?key|secret|password|passwd|access[_-]?token)=)[^&#\s'"<>]*"#).expect("signed URL query")
    });
    let masked = USERINFO.replace_all(input, "${1}***@");
    QUERY.replace_all(&masked, "${1}***").into_owned()
}

pub fn redact_token_prefixes(input: &str) -> String {
    static KNOWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)(^|[^a-z0-9_-]|{ESCAPE_END})(?:gh[pousr]_[a-z0-9_]+|github_pat_[a-z0-9_]+|sk-(?:ant-)?[a-z0-9_-]+|xox[bp]-[a-z0-9-]+|(?:AKIA|ASIA)[a-z0-9]+|AIza[a-z0-9_-]+|eyJ[a-z0-9_-]+(?:\.[a-z0-9_-]+){{0,2}})")).expect("known token prefixes")
    });
    let masked = redact_extra_tokens(input);
    KNOWN.replace_all(&masked, "${1}***").into_owned()
}

fn embeds_token(segment: &str) -> bool {
    segment
        .match_indices(['_', '-'])
        .any(|(at, _)| redact_token_prefixes(&segment[at + 1..]).starts_with("***"))
}

fn redact_path_segment(segment: &str, opaque: &Regex) -> String {
    if embeds_token(segment) {
        return "***".into();
    }
    opaque.replace_all(segment, "***").into_owned()
}

fn redact_tokens(input: &str) -> String {
    static OPAQUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[a-zA-Z0-9+/_=-]{32,}").expect("opaque credential chunks"));
    static PATH_OR_OPAQUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"((?:^|\s)['"`(]*)((?:\\?~|…)?(?:/@?(?:[\w.+~=-]|\\[_~])*)+)|[a-zA-Z0-9+/_=-]{32,}"#,
        )
        .expect("prefixed paths or opaque credential chunks")
    });
    let masked = redact_token_prefixes(input);
    PATH_OR_OPAQUE
        .replace_all(&masked, |captures: &regex::Captures<'_>| {
            let (Some(lead), Some(path)) = (captures.get(1), captures.get(2)) else {
                return "***".to_string();
            };
            let (lead, path) = (lead.as_str(), path.as_str());
            if path.contains('=') || !OPAQUE.is_match(path) {
                return format!("{lead}{}", OPAQUE.replace_all(path, "***"));
            }
            let segments: Vec<_> = path
                .split('/')
                .map(|segment| redact_path_segment(segment, &OPAQUE))
                .collect();
            format!("{lead}{}", segments.join("/"))
        })
        .into_owned()
}

fn anonymize_home(input: &str) -> String {
    static HOME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:[a-z]:[/\\]users[/\\]|/(?:users|home)/)[^/\\\r\n]+")
            .expect("account home paths")
    });
    HOME.replace_all(input, "~").into_owned()
}

fn anonymize_accounts(input: &str) -> String {
    static LABEL: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)((?:\b(?:username|user|login|owner)[ \t]*[:=][ \t]*|--(?:owner|username)(?:=|[ \t]+)))({WORD})")).ok()
    });
    static SWITCH_USER: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(&format!(r#"(?i)((?:^|[\s;&|('"])(?:\S*/)?(?:sudo(?:[ \t]+-\S+(?:[ \t]+[^\s-]\S*)?)*?[ \t]+(?:-[a-z]*u[ \t]*|--user(?:=|[ \t]+))|ssh(?:[ \t]+-\S+(?:[ \t]+[^\s-]\S*)?)*?[ \t]+(?:(?-i:-l)[ \t]*|-o[ \t]*user[ \t]*=[ \t]*)))({WORD})"#)).ok()
    });
    static OWNER_ARG: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(&format!(r#"(?im)((?:^[ \t]*(?:{LIST_MARKER}[ \t]+)*|[;&|('"`]|\b(?:sudo|doas)\b[^\n;&|]*?[ \t])[ \t]*(?:\S*/)?(?:su(?:[ \t]+(?:-[cs]|--command|--shell)[ \t]+{WORD}|[ \t]+-\S*)*|chown(?:[ \t]+-\S+)*)[ \t]+)({WORD})"#)).ok()
    });
    static ADDRESS: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:^|[\s'"])([a-z0-9_.+-]+)@([a-z0-9][a-z0-9.-]*)"#).ok()
    });
    static VERSION: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?i)^\d+(?:\.(?:\d+|x)){0,2}(?:[-+][0-9a-z.-]*)?$").ok());
    static TAG: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:v\d+(?:\.(?:\d+|x)){0,2}(?:[-+][0-9a-z.-]*)?|latest|next|beta|alpha|canary|rc|stable|nightly|lts|main|master|experimental|insiders|edge|dev|preview)$").ok()
    });
    static CONTEXT: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[\s;&|(])(?:\S*/)?(?:(ssh|scp|sftp|rsync|mosh|sshfs|ssh-copy-id)|(npm|npx|pnpm|pnpx|yarn|bun|bunx|uv|uvx|pip|pip3|pipx|cargo|go|deno|gem|brew|corepack|volta|nvm|fnm|asdf|mise))\b").ok()
    });
    let (
        Some(label),
        Some(switch_user),
        Some(owner_arg),
        Some(address),
        Some(version),
        Some(tag),
        Some(context),
    ) = (
        LABEL.as_ref(),
        SWITCH_USER.as_ref(),
        OWNER_ARG.as_ref(),
        ADDRESS.as_ref(),
        VERSION.as_ref(),
        TAG.as_ref(),
        CONTEXT.as_ref(),
    )
    else {
        return "***".into();
    };
    let keep_paths = |capture: &regex::Captures<'_>| {
        if capture[2].contains(['/', '\\']) {
            capture[0].to_string()
        } else {
            format!("{}***", &capture[1])
        }
    };
    let masked = label.replace_all(input, keep_paths);
    let masked = switch_user.replace_all(&masked, keep_paths);
    let masked = owner_arg.replace_all(&masked, keep_paths);
    address
        .replace_all(&masked, |capture: &regex::Captures<'_>| {
            let before = &masked[..capture.get(1).map_or(0, |user| user.start())];
            let segment = before
                .rsplit(['\n', ';', '&', '|'])
                .next()
                .unwrap_or(before);
            let command = context.captures_iter(segment).last();
            let login = command.as_ref().is_some_and(|c| c.get(1).is_some());
            let package = command.as_ref().is_some_and(|c| c.get(2).is_some());
            let host = &capture[2];
            if !login && (version.is_match(host) || package && tag.is_match(host)) {
                capture[0].to_string()
            } else {
                capture[0].replacen(&capture[1], "***", 1)
            }
        })
        .into_owned()
}

fn mask_credentials(raw: &str) -> String {
    let masked = redact_userpass(raw);
    let masked = redact_env(&masked);
    let masked = redact_prose(&masked);
    let masked = redact_credentials(&masked);
    redact_urls(&masked)
}

fn sanitized(raw: &str) -> Option<String> {
    let probe = raw.replace('\\', "");
    let lower = probe.to_ascii_lowercase();
    let env_key = CREDENTIAL_ENV_KEY.find(&probe);
    let credential_syntax = [
        "password",
        "passwd",
        "token",
        "secret",
        "key",
        "authorization",
        "bearer",
        "basic",
    ]
    .iter()
    .any(|key| lower.contains(key))
        || env_key.is_some();
    if raw.as_bytes().windows(3).any(|bytes| {
        bytes[0] == b'%' && bytes[1].is_ascii_hexdigit() && bytes[2].is_ascii_hexdigit()
    }) || raw.contains('\0')
        || lower.contains("--password-stdin")
        || env_key.is_some_and(|key| probe[key.end()..].trim().is_empty())
        || (credential_syntax && (!balanced_quotes(raw) || raw.contains(['$', '`'])))
        || (raw.contains('\\')
            && (credential_syntax
                || redact_tokens(&probe) != probe
                || crate::utils::redact::contains_registered_secret(&probe)
                || ["/users/", "/home/", ":users", "://"]
                    .iter()
                    .any(|part| lower.contains(part))))
        || lower.contains("-----begin")
        || (lower.contains("security")
            && (lower.contains("find-generic-password")
                || lower.contains("find-internet-password")))
    {
        return None;
    }
    let masked = redact_tokens(&mask_credentials(raw));
    let masked = crate::domain::tool_text::redact_sensitive_for_placeholder(&masked);
    let masked = crate::utils::redact::redact_known_secrets(&masked);
    let masked = anonymize_accounts(&anonymize_home(&masked));
    let dequoted = masked.replace(['\'', '"'], "");
    if dequoted != masked
        && (mask_credentials(&dequoted) != dequoted
            || redact_tokens(&dequoted) != dequoted
            || anonymize_home(&dequoted) != dequoted
            || anonymize_accounts(&dequoted) != dequoted
            || crate::utils::redact::contains_registered_secret(&dequoted))
    {
        return None;
    }
    Some(suppress_links(&masked))
}

pub fn safe_section(raw: &str) -> Option<String> {
    for line in raw.lines() {
        if credential_executable_line(line) {
            return None;
        }
        if let Some(command) = line.trim().strip_prefix("└ Bash ") {
            if credential_command(command) {
                return None;
            }
        }
    }
    let masked = sanitized(raw)?;
    if masked
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return None;
    }
    Some(masked.replace('@', "@\u{200b}"))
}

const SHOWN_CHARS: usize = 900;

pub fn choice_text(text: &str) -> (String, bool) {
    let mut changes = CardChanges::default();
    let shown = permission_text(text, &mut changes);
    let shown: String = shown.chars().take(SHOWN_CHARS).collect();
    let whole = shown == text;
    (shown, whole)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Mask {
    Home,
    Secret,
    Lines,
}

type Masks = Vec<(std::ops::Range<usize>, Mask)>;

fn mark_lines(raw: &str, start: usize, end: usize, masks: &mut Masks) {
    let left = raw[..start].rfind('\n').map_or(0, |i| i + 1);
    let right = raw[end..].find('\n').map_or(raw.len(), |i| end + i);
    masks.push((left..right, Mask::Lines));
}

fn registered_values(text: &str, at: &[usize], masks: &mut Masks) {
    use crate::utils::redact::contains_registered_secret as contains;
    let mut from = 0;
    while contains(&text[from..]) {
        let (mut lo, mut hi) = (from, text.len());
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if contains(&text[from..text.floor_char_boundary(mid)]) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let end = hi;
        lo = from;
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if contains(&text[text.ceil_char_boundary(mid)..end]) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        masks.push((at[lo]..at[end - 1] + 1, Mask::Secret));
        from = lo + text[lo..].chars().next().unwrap().len_utf8();
    }
}

fn value_end(raw: &str, start: usize) -> Option<usize> {
    let line = raw[..start].rfind('\n').map_or(0, |i| i + 1);
    let mut chars = raw[line..].char_indices();
    let mut quote = None;
    let separator = |c| {
        matches!(
            c,
            ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')'
        )
    };
    while let Some((i, c)) = chars.next() {
        let at = line + i;
        match (quote, c) {
            (Some((q, open)), c) if c == q => {
                if open < start
                    && at >= start
                    && (chars.as_str().is_empty() || chars.as_str().starts_with(separator))
                {
                    return Some(at);
                }
                quote = None;
            }
            (Some(('\'', _)), _) => {}
            (_, '\\') => {
                chars.next()?;
            }
            (None, '\'' | '"') => quote = Some((c, at)),
            (None, '$') if at >= start && chars.as_str().starts_with('(') => return None,
            (None, c) if at >= start && separator(c) => return Some(at),
            _ => {}
        }
    }
    quote.is_none().then_some(raw.len())
}

fn permission_masks(raw: &str) -> Masks {
    static HOME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)(?:[a-z]:[/\\]users[/\\]|/(?:users|home)/)[\p{L}\p{N}_.-]+"#).unwrap()
    });
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)(?:\b(?:[a-z0-9_-]*(?:pass|pwd|auth|cred|token|secret|database_url|api[_-]?key|private[_-]?key)[a-z0-9_-]*|[a-z0-9_-]+[_-]key|pw|api key)[ \t]*[:=]|",
            r"\b(?:password|passwd|token|api[_ -]?key|secret|passphrase|bearer|basic|[a-z0-9_]*(?:_authToken|secret_access_key))[ \t]+(?:(?:is|was)[ \t]+)?|",
            r"비밀번호[ \t]*(?:는|은|[:=])|(?:^|[\s;&|])(?:--(?:client[_-]secret|password|passwd|token|api[_-]?key|secret|cookie)(?:[ \t]*=|[ \t]+))|",
            r"\b(?:sshpass[ \t]+-p|redis-cli[ \t]+-a|htpasswd[ \t]+-b[ \t]+\S+[ \t]+\S+)[ \t]+|",
            r"[?&](?:x-amz-[a-z0-9-]+|sig(?:nature)?)=)[ \t]*"
        )).unwrap()
    });
    static SHORT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)(?:^|[\s;&|])(-[pP]|-[a-zA-Z]*?b[ \t]*|(?i:-u[ \t]*|--user(?:[ \t]*=[ \t]*|[ \t]+)))").unwrap()
    });
    static HEADER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:authorization|(?:set-)?cookie)[ \t]*:[ \t]*(?:(?:bearer|basic)[ \t]+)?")
            .unwrap()
    });
    static URL: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://([^\s/<>]+)@"#).unwrap());
    static BLOCK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)-----BEGIN(?: ([^\r\n-]+)-----)?").unwrap());
    static WORDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"[a-zA-Z0-9_.+-]+(?:@[a-zA-Z0-9.-]+)?").unwrap());
    let mut masks = Vec::new();
    for home in HOME.find_iter(raw) {
        let mut range = home.range();
        let before = &raw[..range.start];
        if before.ends_with(['\'', '"']) || home.as_str().contains(':') {
            let tail = &raw[range.end..];
            if let Some(i) = tail.find(['/', '\\', '\'', '"', '\r', '\n', ';', '|', '&']) {
                let rest = &tail[..i];
                if rest.starts_with(' ')
                    && !rest.ends_with(' ')
                    && rest
                        .chars()
                        .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '.' | '_'))
                {
                    range.end += i;
                }
            }
        }
        masks.push((range, Mask::Home));
    }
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
    if probe != raw && crate::utils::redact::contains_registered_secret(raw) {
        registered_values(raw, &(0..raw.len()).collect::<Vec<_>>(), &mut masks);
    }
    registered_values(&probe, &at, &mut masks);
    let original = |m: regex::Match<'_>| at[m.start()]..at[m.end() - 1] + 1;
    let lower = probe.to_ascii_lowercase();
    for cap in BLOCK.captures_iter(&lower) {
        let begin = cap.get(0).unwrap();
        let start = at[begin.start()];
        let end = cap.get(1).and_then(|label| {
            let close = format!("-----end {}-----", label.as_str());
            let i = lower[begin.end()..].find(&close)?;
            Some(at[begin.end() + i + close.len() - 1] + 1)
        });
        if let Some(end) = end {
            masks.push((start..end, Mask::Secret));
        } else {
            mark_lines(raw, start, raw.len(), &mut masks);
            break;
        }
    }
    for header in HEADER.find_iter(&probe) {
        let name = original(header);
        let before = &raw[..name.start];
        let start = name.end;
        let end = if before.ends_with(['\'', '"']) {
            value_end(raw, name.start - 1).map(|end| {
                if raw[..end].ends_with(['\'', '"']) {
                    end - 1
                } else {
                    end
                }
            })
        } else {
            let mut end = start;
            for line in raw[start..].split_inclusive('\n') {
                if end > start && !line.starts_with([' ', '\t']) {
                    break;
                }
                end += line.len();
            }
            Some(raw[..end].trim_end_matches(['\n', '\r']).len().max(start))
        };
        if let Some(end) = end {
            if end > start {
                masks.push((start..end, Mask::Secret));
            }
        } else {
            mark_lines(raw, start, raw.len(), &mut masks);
        }
    }
    for flag in SHORT.captures_iter(&probe) {
        let flag = flag.get(1).unwrap();
        let start = original(flag).end;
        let cookie = flag.as_str().trim_end().ends_with('b');
        if cookie && !lower.contains("curl") {
            continue;
        }
        if let Some(end) = value_end(raw, start) {
            if end > start
                && (cookie
                    || flag.as_str().eq_ignore_ascii_case("-p")
                    || raw[start..end].contains(':'))
            {
                masks.push((start..end, Mask::Secret));
            }
        } else {
            mark_lines(raw, start, raw.len(), &mut masks);
        }
    }
    for key in PREFIX.find_iter(&probe) {
        let mut start = original(key).end;
        let tail = &raw[start..];
        if tail.starts_with(['\n', '\r']) {
            start = raw.len() - tail.trim_start().len();
        }
        if HEADER.is_match(key.as_str()) {
            continue;
        }
        if raw[start..].starts_with("$(") {
            mark_lines(raw, start, start, &mut masks);
        } else if let Some(end) = value_end(raw, start) {
            if end > start {
                masks.push((start..end, Mask::Secret));
            }
        } else {
            mark_lines(raw, start, raw.len(), &mut masks);
        }
    }
    for c in URL.captures_iter(&probe) {
        masks.push((original(c.get(1).unwrap()), Mask::Secret));
    }
    for word in WORDS.find_iter(&probe) {
        let s = word.as_str();
        let range = original(word);
        if s.contains('@') && masks.iter().any(|(r, _)| r.contains(&range.start)) {
            continue;
        }
        if redact_token_prefixes(s) != s
            || embeds_token(s)
            || s.contains('@') && crate::domain::tool_text::redact_sensitive_for_placeholder(s) != s
        {
            masks.push((range, Mask::Secret));
        }
    }
    let mut check = raw.as_bytes().to_vec();
    for (range, _) in &masks {
        for c in &mut check[range.clone()] {
            if *c != b'\n' {
                *c = 0;
            }
        }
    }
    let check = std::str::from_utf8(&check).unwrap();
    let mut offset = 0;
    for line in check.split_inclusive('\n') {
        let line = line.trim_end_matches('\n');
        let plain = line.replace(['\\', '\'', '"'], "");
        let uncertain = |part: &str| {
            let part = HEADER
                .find(part)
                .filter(|header| header.end() == part.len())
                .map_or(part, |header| &part[..header.start()]);
            let part = part.trim_end();
            !part.is_empty() && (mask_credentials(part) != part || mask_raw_secrets(part) != part)
        };
        if [line, &plain].into_iter().any(|s| {
            credential_executable_line(&s.replace('\0', " ")) || s.split('\0').any(uncertain)
        }) {
            mark_lines(raw, offset, offset + line.len(), &mut masks);
        }
        offset += line.len() + 1;
    }
    masks
}

pub fn permission_text(raw: &str, changes: &mut CardChanges) -> String {
    let mut masks = permission_masks(raw);
    masks.sort_unstable_by_key(|(range, _)| range.start);
    let mut merged: Masks = Vec::new();
    for (range, kind) in masks {
        if let Some((last, prior)) = merged.last_mut()
            && last.end > range.start
        {
            last.end = last.end.max(range.end);
            *prior = (*prior).max(kind);
        } else {
            merged.push((range, kind));
        }
    }
    let mut output = String::new();
    let mut cursor = 0;
    for (range, kind) in merged {
        output.push_str(&raw[cursor..range.start]);
        match kind {
            Mask::Home => {
                changes.homes += 1;
                output.push('~');
            }
            Mask::Secret => {
                changes.secrets += 1;
                output.push_str("***");
            }
            Mask::Lines => {
                let count = raw[range.clone()].split('\n').count();
                changes.lines += count;
                output.push_str(&format!("[{count}줄 가림]"));
            }
        }
        cursor = range.end;
    }
    output.push_str(&raw[cursor..]);
    changes.visible(&output)
}

pub fn text(raw: &str, limit: usize) -> Option<String> {
    text_masked(&sanitized(raw)?, limit)
}

fn text_masked(masked: &str, limit: usize) -> Option<String> {
    let first = masked.lines().next()?.trim();
    if first.is_empty() {
        return None;
    }
    let mut output = String::new();
    for ch in first.chars() {
        let unit = match ch {
            '@' => "@\u{200b}".to_string(),
            '\\' | '`' | '*' | '_' | '~' | '|' | '[' | ']' | '(' | ')' | '<' | '>' | '#' => {
                format!("\\{ch}")
            }
            ch if ch.is_control() => return None,
            _ => ch.to_string(),
        };
        if output.chars().count() + unit.chars().count() > limit {
            output.push('…');
            break;
        }
        output.push_str(&unit);
    }
    Some(output)
}

pub(crate) fn shell_comment_split(raw: &str) -> Option<(&str, &str)> {
    let (line, body) = raw.split_once('\n')?;
    let comment = line.trim_start().strip_prefix('#')?;
    let body = body.trim_start();
    let has_command = body
        .lines()
        .map(str::trim)
        .any(|l| !l.is_empty() && !l.starts_with('#'));
    (!comment.starts_with('!') && !comment.trim().is_empty() && has_command)
        .then_some((comment.trim(), body))
}

fn shell_text(raw: &str, cwd: Option<&str>) -> Option<String> {
    let (comment, body) = shell_comment_split(raw).unzip();
    if let Some(description) = comment.and_then(|c| description_text(c, true)) {
        return Some(description);
    }
    let command = body.unwrap_or(raw);
    let Some(masked) = shell_masked(command, 0) else {
        return code_mode::first_executable(command);
    };
    compact_long_shell(masked.lines().next()?.trim(), cwd).or_else(|| text_masked(&masked, 80))
}

fn compact_long_shell(masked: &str, cwd: Option<&str>) -> Option<String> {
    masked.chars().nth(80)?;
    let (label, path) = code_mode::shell_target(masked, cwd)?;
    let compact = match path.rsplit_once('/') {
        Some((_, name)) if label.len() + path.chars().count() >= 80 => format!("{label} …/{name}"),
        _ => format!("{label} {path}"),
    };
    Some(text_masked(&compact, 80)?.chars().take(80).collect())
}

fn shell_assignment_key(word: &str) -> Option<&str> {
    static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[(\{]*[A-Za-z_][A-Za-z0-9_]*\+?=").expect("shell assignment key")
    });
    ASSIGNMENT.find(word).map(|key| key.as_str())
}

fn mask_shell_assignments(input: &str) -> Option<String> {
    if SHELL_WORDS.find_iter(input).any(|word| {
        shell_assignment_key(word.as_str())
            .is_some_and(|key| word.as_str()[key.len()..].starts_with('('))
    }) {
        return None;
    }
    Some(
        SHELL_WORDS
            .replace_all(input, |captures: &regex::Captures<'_>| {
                let word = &captures[0];
                match shell_assignment_key(word) {
                    Some(key) => format!("{key}***"),
                    None => word.to_owned(),
                }
            })
            .into_owned(),
    )
}

fn credential_assignment(input: &str) -> bool {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)\b(?:[a-z0-9_]*(?:token|secret)[a-z0-9_]*|[a-z0-9_]+_key|api_?key|private_?key)['"]?[ \t]*="#)
            .expect("secret shell assignment")
    });
    SHELL_WORDS.find_iter(input).any(|word| {
        shell_assignment_key(word.as_str()).is_some_and(|key| {
            let key = key.trim_start_matches(['(', '{']).replace("+=", "=");
            CREDENTIAL_ENV_KEY.is_match(&key) || KEY.is_match(&key)
        })
    })
}

fn sensitive_shell(input: &str) -> bool {
    let probe = input.replace(['\'', '"'], "");
    credential_command(input)
        || credential_assignment(&probe)
        || redact_token_prefixes(&probe) != probe
}

fn shell_masked(raw: &str, depth: usize) -> Option<String> {
    if depth > 8 || raw.contains('\\') || raw.contains("<<") || !balanced_quotes(raw) {
        return None;
    }
    static UNWRAP: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r#"(?s)^\s*(?:(?:env\s+(?:(?:-i|--ignore-environment)\s+)*)|(?:command\s+)|(?:timeout\s+[0-9.]+[smhd]?\s+))*(?:\S*/)?(?:sh|bash|zsh|dash)\s+(?:-l\s+)?(?:-c|-lc)\s+(?:'([^']*)'|"([^"]*)")\s*((?:(?:&&|\|\||[;|])\s*.+)?)$"#).ok()
    });
    if let Some(captures) = UNWRAP.as_ref()?.captures(raw) {
        let inner = shell_masked(
            captures.get(1).or_else(|| captures.get(2))?.as_str(),
            depth + 1,
        )?;
        let rest = captures.get(3)?.as_str();
        return if rest.is_empty() {
            Some(inner)
        } else {
            Some(format!("{inner} {}", shell_masked(rest, depth + 1)?))
        };
    }
    let mut masked = String::new();
    let mut substitutions = Vec::new();
    let mut cursor = 0;
    while cursor < raw.len() {
        let tail = &raw[cursor..];
        let ch = tail.chars().next()?;
        if tail.starts_with("$(") || ch == '`' {
            let start = cursor + if ch == '`' { 1 } else { 2 };
            let end = if ch == '`' {
                start + raw[start..].find('`')?
            } else {
                let mut level = 1;
                raw[start..].char_indices().find_map(|(index, ch)| {
                    match ch {
                        '(' => level += 1,
                        ')' => level -= 1,
                        _ => {}
                    }
                    (level == 0).then_some(start + index)
                })?
            };
            let inner = shell_masked(&raw[start..end], depth + 1)?;
            let substitution = if ch == '`' {
                format!("`{inner}`")
            } else {
                format!("$({inner})")
            };
            substitutions.push(substitution);
            masked.push_str(&format!("\u{e002}{}\u{e003}", substitutions.len() - 1));
            cursor = end + 1;
            continue;
        }
        if ch == '$' {
            static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"^\$(?:[a-zA-Z_][a-zA-Z0-9_]*|\{[a-zA-Z_][a-zA-Z0-9_]*\})")
                    .expect("variable name references")
            });
            let reference = REFERENCE.find(tail)?.as_str();
            if tail[reference.len()..].trim_start().starts_with('=') {
                return None;
            }
            masked.push_str(if short_reference(reference) {
                reference
            } else {
                "$***"
            });
            cursor += reference.len();
            continue;
        }
        masked.push(ch);
        cursor += ch.len_utf8();
    }
    if sensitive_shell(&masked) {
        return None;
    }
    let masked = mask_shell_assignments(&masked)?;
    static REFERENCES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\$(?:[a-zA-Z_][a-zA-Z0-9_]*|\{[a-zA-Z_][a-zA-Z0-9_]*\})")
            .expect("visible variable references")
    });
    let masked = redact_token_prefixes(&masked);
    let masked = crate::utils::redact::redact_known_secrets(&masked);
    let mut references = Vec::new();
    let protected = REFERENCES.replace_all(&masked, |capture: &regex::Captures<'_>| {
        if !short_reference(&capture[0]) {
            return capture[0].to_string();
        }
        references.push(capture[0].to_string());
        format!("\u{e000}{}\u{e001}", references.len() - 1)
    });
    let mut masked = sanitized(&protected)?;
    for (index, reference) in references.iter().enumerate() {
        masked = masked.replace(&format!("\u{e000}{index}\u{e001}"), reference);
    }
    for (index, substitution) in substitutions.iter().enumerate() {
        masked = masked.replace(&format!("\u{e002}{index}\u{e003}"), substitution);
    }
    Some(masked)
}

fn balanced_quotes(raw: &str) -> bool {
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

fn normalized(path: &str) -> String {
    let path = path.replace('\\', "/");
    let absolute = path.starts_with('/');
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            ".." if absolute => {}
            _ => parts.push(part),
        }
    }
    format!("{}{}", if absolute { "/" } else { "" }, parts.join("/"))
}

fn private_path(path: &str) -> bool {
    path.replace('\\', "/").split('/').any(|part| {
        let part = part.to_ascii_lowercase();
        part.starts_with(".env")
            || matches!(part.as_str(), ".ssh" | ".gnupg" | "id_rsa" | "id_ed25519")
            || part.ends_with(".pem")
            || part.ends_with(".key")
            || ["credential", "secret", "keychain"]
                .iter()
                .any(|needle| part.contains(needle))
    })
}

fn path_text(raw: &str, cwd: Option<&str>) -> Option<String> {
    path_summary(raw, cwd, |p| text(p, 120))
}

fn mask_raw_secrets(raw: &str) -> String {
    let masked = redact_token_prefixes(raw);
    let masked = crate::domain::tool_text::redact_sensitive_for_placeholder(&masked);
    crate::utils::redact::redact_known_secrets(&masked)
}

fn path_summary(raw: &str, cwd: Option<&str>, show: fn(&str) -> Option<String>) -> Option<String> {
    if raw.is_empty() || raw.contains(['\n', '\r', '\0', '%']) {
        return None;
    }
    let masked = |path: &str| normalized(&mask_raw_secrets(path));
    let path = masked(raw);
    let absolute = path.starts_with('/') || path.as_bytes().get(1) == Some(&b':');
    let private_base = !absolute && cwd.is_some_and(private_path);
    let cwd = cwd.map(masked);
    let resolved = match &cwd {
        Some(cwd) if !absolute => normalized(&format!("{cwd}/{path}")),
        _ => path.clone(),
    };
    if private_path(raw) || private_base {
        return Some("[비공개 파일]".into());
    }
    let relative = cwd.as_ref().and_then(|cwd| {
        resolved
            .strip_prefix(&format!("{cwd}/"))
            .or_else(|| (resolved == *cwd).then_some("."))
    });
    let visible = if let Some(relative) = relative {
        relative.to_string()
    } else if !absolute && !path.starts_with("../") && cwd.is_none() {
        path
    } else {
        let anonymous = anonymize_home(&resolved);
        let parts: Vec<_> = anonymous
            .split('/')
            .filter(|part| !part.is_empty())
            .collect();
        format!("…/{}", parts[parts.len().saturating_sub(2)..].join("/"))
    };
    show(&visible)
}

fn edit_counts(value: &Value) -> Option<(usize, usize)> {
    if let Some(edits) = value.get("edits").and_then(Value::as_array) {
        return edits.iter().try_fold((0, 0), |(added, removed), edit| {
            let (a, r) = edit_counts(edit)?;
            Some((added + a, removed + r))
        });
    }
    Some((
        value.get("new_string")?.as_str()?.lines().count(),
        value.get("old_string")?.as_str()?.lines().count(),
    ))
}

fn patch_summary(input: &str, cwd: Option<&str>) -> Option<String> {
    let parsed = serde_json::from_str::<Value>(input).ok();
    let patch = parsed
        .as_ref()
        .and_then(|value| value.as_str().or_else(|| field(value, &["patch", "input"])))
        .unwrap_or(input);
    if !patch.starts_with("*** Begin Patch\n") || !patch.trim_end().ends_with("*** End Patch") {
        return None;
    }
    let mut target = None;
    let (mut added, mut removed) = (0, 0);
    for line in patch.lines() {
        for prefix in ["*** Add File: ", "*** Update File: ", "*** Delete File: "] {
            if let Some(path) = line.strip_prefix(prefix) {
                target.get_or_insert(path);
            }
        }
        added += usize::from(line.starts_with('+'));
        removed += usize::from(line.starts_with('-'));
    }
    let path = path_text(target?, cwd)?;
    Some(format!("{path} (+{added} −{removed})"))
}

pub fn description_text(description: &str, reject_credentials: bool) -> Option<String> {
    if description.lines().any(credential_executable_line) {
        return None;
    }
    let masked = sanitized(description)?;
    if reject_credentials && masked != suppress_links(&anonymize_home(description)) {
        return None;
    }
    text_masked(&masked, 60)
}

fn mcp_summary(server: &str, tool: &str) -> Option<String> {
    let valid = |ch: char| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.');
    if [server, tool]
        .iter()
        .any(|id| !(1..=80).contains(&id.len()) || !id.chars().all(valid))
    {
        return None;
    }
    text(&format!("{server} · {tool}"), 100)
}

pub fn safe_tool_summary(name: &str, input: &str, cwd: Option<&str>) -> Option<String> {
    if input.len() > 262_144 {
        return None;
    }
    let key = tool_key(name);
    if key.starts_with("mcp__") {
        let name = name.trim();
        let original = name.strip_prefix("functions.").unwrap_or(name);
        let (server, tool) = original.get(5..)?.split_once("__")?;
        return mcp_summary(server, tool);
    }
    if key == "apply_patch" {
        return patch_summary(input, cwd);
    }
    let value = tool_input_value(input);
    if !value.is_object() {
        return (key == "exec")
            .then(|| code_mode::summary(value.as_str().unwrap_or(input), cwd))
            .flatten();
    }
    let cwd = field(&value, &["workdir", "cwd"]).or(cwd);
    match class(name).as_str() {
        "MCP" if key == "call_mcp_tool" => {
            mcp_summary(value["ServerName"].as_str()?, value["ToolName"].as_str()?)
        }
        _ if key == "manage_task" => match value["Action"].as_str()? {
            action @ ("list" | "kill" | "status" | "send_input") => text(action, 60),
            _ => None,
        },
        _ if key == "exec" => Some(code_mode::command(field(&value, &["command", "cmd"])?, cwd)),
        "Bash" => match field(&value, &["description"]) {
            Some(description) => description_text(description, true),
            None => shell_text(field(&value, &["command", "cmd"])?, cwd),
        },
        "Read" | "Edit" | "Write" => {
            let paths = ["file_path", "path", "Path", "notebook_path"];
            let path = path_text(field(&value, &paths)?, cwd)?;
            Some(match edit_counts(&value) {
                Some((added, removed)) => format!("{path} (+{added} −{removed})"),
                None => path,
            })
        }
        "Grep" | "Glob" => {
            let pattern = text(field(&value, &["pattern", "query"])?, 50)?;
            match field(&value, &["path", "cwd"]) {
                Some(path) => Some(format!("\"{pattern}\" · {}", path_text(path, cwd)?)),
                None => Some(format!("\"{pattern}\"")),
            }
        }
        "Task" => description_text(field(&value, &["description"])?, false),
        "WebSearch" => text(field(&value, &["query", "search_term"])?, 60),
        "WebFetch" => {
            let url = url::Url::parse(&mask_raw_secrets(field(&value, &["url"])?)).ok()?;
            if !matches!(url.scheme(), "http" | "https") {
                return None;
            }
            text(&format!("{}{}", url.host_str()?, url.path()), 100)
        }
        _ => None,
    }
}

pub(crate) fn plain_tool_summary(name: &str, input: &str, cwd: Option<&str>) -> Option<String> {
    let escaped = safe_tool_summary(name, input, cwd)?;
    let mut chars = escaped.chars().filter(|ch| *ch != '\u{200b}');
    let plain = std::iter::from_fn(|| match chars.next()? {
        '\\' => chars.next(),
        ch => Some(ch),
    });
    Some(plain.take(120).collect())
}

const CARD_EXECUTABLES: &[&str] = &[
    "cargo", "curl", "gh", "git", "grep", "ls", "make", "npm", "python3", "rg", "sed", "wc",
];

pub fn tool_card_extras(
    name: &str,
    input: &str,
    summary: Option<&str>,
) -> (Option<String>, Option<String>) {
    let value = tool_input_value(input);
    if input.len() > 262_144 || !value.is_object() {
        return (None, None);
    }
    let identifier = |raw: &str, extra: &[char]| {
        (1..=48).contains(&raw.len())
            && !raw.starts_with(['-', ':'])
            && !raw.ends_with(['-', ':', '_', '.'])
            && !raw.split("__").any(str::is_empty)
            && raw.chars().all(|ch| {
                ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':') || extra.contains(&ch)
            })
    };
    let key = tool_key(name);
    if key == "skill" {
        let skill = field(&value, &["skill"]).filter(|skill| {
            identifier(skill, &[])
                && redact_tokens(skill) == *skill
                && !crate::utils::redact::contains_registered_secret(skill)
        });
        return (skill.map(str::to_owned), None);
    }
    if key == "toolsearch" {
        let count = field(&value, &["query"])
            .and_then(|query| query.strip_prefix("select:"))
            .filter(|names| names.split(',').all(|name| identifier(name, &['.'])))
            .map(|names| format!("도구 {}개 선택", names.split(',').count()));
        return (None, count);
    }
    let detail = summary.and_then(|summary| match class(name).as_str() {
        "Bash" if field(&value, &["description"]).is_some() => {
            let command = field(&value, &["command", "cmd"])?;
            let first = command.split_whitespace().next()?;
            let executable = CARD_EXECUTABLES.iter().find(|safe| **safe == first)?;
            (!credential_command(command)).then(|| format!("{executable} · {summary}"))
        }
        "Read" => {
            let line = |key| value.get(key).and_then(Value::as_u64).filter(|n| *n > 0);
            let range = [
                line("offset").map(|n| format!("{n}줄부터")),
                line("limit").map(|n| format!("최대 {n}줄")),
            ];
            let range: Vec<_> = range.into_iter().flatten().collect();
            (!range.is_empty()).then(|| format!("{summary} · {}", range.join(" ")))
        }
        _ => None,
    });
    (None, detail)
}

pub fn tool_input_value(input: &str) -> Value {
    match serde_json::from_str::<Value>(input).unwrap_or(Value::Null) {
        Value::String(raw) => serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw)),
        value => value,
    }
}

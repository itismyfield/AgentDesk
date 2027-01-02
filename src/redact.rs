use regex::{Regex, RegexSet};
use std::borrow::Cow;
use std::ops::Range;
mod card;
mod headers;
mod identity;
#[cfg(test)]
mod tests;
pub use card::{balanced_quotes, redact_card};
pub use headers::contains_sensitive_header_prefix;
pub use identity::{anonymize_home, redact_text_with_identity};

use serde_json::Value;
use std::sync::{LazyLock, RwLock};
use url::Url;

const ESCAPE_END: &str = r"(?-i:\\[nrt]|(?:\x1b|\\u001[bB])\[[0-9;]*m)";
const BEARER: &str = r"Bearer(?:\\\r?\n|\s)+(?:\x1b\[[0-9;]*m(?:\\\r?\n|\s)*)*";
const VALUE_GAP: &str = r"[ \t]*(?:\r?\n[ \t]*)?";
const SECRET_KEY: &str = r"(?:[A-Z0-9_-]*(?:TOKEN|SECRET|PASSW(?:OR)?D|DATABASE_URL|API[_-]?KEY|PRIVATE[_-]?KEY)[A-Z0-9_-]*|[A-Z0-9_-]+[_-]KEY|PWD|CREDENTIALS?)";
const QUOTED: &str = r#""(?:\\.|[^"\\\r\n])*"|'(?:\\.|[^'\\\r\n])*'"#;
static ASSIGNMENT_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)^(?:{QUOTED}(?:{QUOTED}|[a-z0-9._+-])*|(?:{SECRET_KEY}['"]?[ \t]*[:=]{VALUE_GAP}(?:{QUOTED})?|{BEARER}|\S)+)"#
    ))
    .unwrap()
});
static SECRET_KEY_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){SECRET_KEY}$")).unwrap());
static KNOWN_SECRETS: LazyLock<RwLock<Vec<String>>> = LazyLock::new(|| RwLock::new(Vec::new()));

const MIN_REGISTERED_SECRET_LEN: usize = 6;

pub fn mask_dsn_password(input: &str) -> String {
    redact_text(input)
}

fn dsn_password(input: &str) -> Option<String> {
    let url = Url::parse(input).ok()?;
    if !matches!(url.scheme(), "postgres" | "postgresql") {
        return None;
    }
    url.password()
        .filter(|password| !password.trim().is_empty())
        .map(ToString::to_string)
}

pub fn register_known_secret(secret: &str) {
    let secret = secret.trim();
    if secret.len() < MIN_REGISTERED_SECRET_LEN || secret == "***" {
        return;
    }
    let mut guard = match KNOWN_SECRETS.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if !guard.iter().any(|existing| existing == secret) {
        guard.push(secret.to_string());
        guard.sort_by_key(|value| std::cmp::Reverse(value.len()));
    }
}

pub fn register_secret_or_dsn(value: &str) {
    if let Some(password) = dsn_password(value) {
        register_known_secret(&password);
    }
    register_known_secret(value);
}

pub fn register_common_env_secrets() {
    for key in [
        "DATABASE_URL",
        "POSTGRES_TEST_DATABASE_URL_BASE",
        "DISCORD_TOKEN",
        "AGENTDESK_AUTH_TOKEN",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "MEMENTO_ACCESS_KEY",
        "MEMENTO_MCP_TOKEN",
    ] {
        if let Ok(value) = std::env::var(key) {
            register_secret_or_dsn(&value);
        }
    }

    for (key, value) in std::env::vars() {
        let upper = key.to_ascii_uppercase().replace('-', "_");
        if upper.contains("TOKEN")
            || upper.contains("SECRET")
            || upper.contains("PASSWORD")
            || upper.contains("API_KEY")
            || upper.contains("APIKEY")
            || upper.contains("PRIVATE_KEY")
            || upper.contains("PRIVATEKEY")
        {
            register_secret_or_dsn(&value);
        }
    }
}

pub fn is_cookie_header_name(name: &str) -> bool {
    let name = name.trim();
    name.eq_ignore_ascii_case("cookie") || name.eq_ignore_ascii_case("set-cookie")
}

pub fn is_secret_key_name(name: &str) -> bool {
    let name = name.trim();
    SECRET_KEY_NAME_RE.is_match(name) && !identifier(name)
}

fn quoted_json(text: &str) -> String {
    Value::from(text).to_string()
}

fn masked_cookie_json(value: &Value, marker: &str) -> String {
    match value {
        Value::Array(values) => {
            let items: Vec<_> = values
                .iter()
                .map(|value| masked_cookie_json(value, marker))
                .collect();
            format!("[{}]", items.join(","))
        }
        _ => quoted_json(marker),
    }
}

pub fn serialize_redacted_json(value: &Value) -> String {
    let marker = "***";
    match value {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(inner @ (Value::Array(_) | Value::Object(_))) => {
                quoted_json(&serialize_redacted_json(&inner))
            }
            _ => quoted_json(&redact_text_with_identity(text)),
        },
        Value::Array(values) => {
            let mut follows_cookie_name = false;
            let items: Vec<_> = values
                .iter()
                .map(|value| {
                    let item = if follows_cookie_name {
                        masked_cookie_json(value, marker)
                    } else {
                        serialize_redacted_json(value)
                    };
                    follows_cookie_name = value.as_str().is_some_and(is_cookie_header_name);
                    item
                })
                .collect();
            format!("[{}]", items.join(","))
        }
        Value::Object(fields) => {
            let items: Vec<_> = fields
                .iter()
                .map(|(key, value)| {
                    let shown =
                        if is_secret_key_name(key) || key.eq_ignore_ascii_case("authorization") {
                            quoted_json(marker)
                        } else if is_cookie_header_name(key) {
                            masked_cookie_json(value, marker)
                        } else {
                            serialize_redacted_json(value)
                        };
                    format!("{}:{shown}", quoted_json(&redact_text_with_identity(key)))
                })
                .collect();
            format!("{{{}}}", items.join(","))
        }
        _ => value.to_string(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mask {
    Secret,
    UserInfo,
    Argument,
    Header,
    Single,
    Double,
    Bearer,
    Home,
    Email,
}

impl Mask {
    fn replacement(self) -> &'static str {
        match self {
            Self::Secret | Self::UserInfo | Self::Argument | Self::Header => "***",
            Self::Single => "***'",
            Self::Double => "***\"",
            Self::Bearer => "Bearer ***",
            Self::Home => "~",
            Self::Email => "***@***",
        }
    }
}

type Masks = Vec<(Range<usize>, Mask)>;

fn render<'a>(text: &'a str, mut masks: Masks) -> (Cow<'a, str>, usize, usize) {
    if masks.is_empty() {
        return (Cow::Borrowed(text), 0, 0);
    }
    masks.sort_unstable_by_key(|(r, kind)| (r.start, std::cmp::Reverse(r.end), *kind as u8));
    let mut spans = masks.into_iter().peekable();
    let mut out = String::with_capacity(text.len());
    let (mut cursor, mut secrets, mut homes) = (0, 0, 0);
    while let Some((mut range, mut kind)) = spans.next() {
        while let Some((next, other)) = spans.next_if(|(next, _)| next.start < range.end) {
            range.end = range.end.max(next.end);
            if kind == Mask::Home && other != Mask::Home {
                kind = Mask::Secret;
            }
        }
        out.push_str(&text[cursor..range.start]);
        out.push_str(kind.replacement());
        if kind == Mask::Home {
            homes += 1;
        } else {
            secrets += 1;
        }
        cursor = range.end;
    }
    out.push_str(&text[cursor..]);
    (Cow::Owned(out), secrets, homes)
}

fn registered() -> std::sync::RwLockReadGuard<'static, Vec<String>> {
    KNOWN_SECRETS.read().unwrap_or_else(|e| e.into_inner())
}

pub fn contains_registered_secret(text: &str) -> bool {
    registered().iter().any(|s| text.contains(s))
}

fn registered_values(text: &str, masks: &mut Masks) {
    for secret in registered().iter() {
        let mut from = 0;
        while let Some(offset) = text[from..].find(secret) {
            let start = from + offset;
            masks.push((start..start + secret.len(), Mask::Secret));
            from = text.ceil_char_boundary(start + 1);
        }
    }
}

pub fn redact_text(input: &str) -> String {
    redact_cow(input).into_owned()
}

pub fn redact_cow(input: &str) -> Cow<'_, str> {
    render(input, secret_masks(input)).0
}

pub fn redact_text_with_count(input: &str) -> (String, usize) {
    let (text, count, _) = render(input, secret_masks(input));
    (text.into_owned(), count)
}

pub fn contains_secret(input: &str) -> bool {
    !secret_masks(input).is_empty()
}

const PREFIXES: &str = r"(?i)(?:(?P<scoped>gh[pousr]_|github_pat_|glpat-|glptt-|shpat_)[a-z0-9_-]+|sk-[a-z0-9_-]+|xox[a-z][.-][a-z0-9_.-]+|(?:AKIA|ASIA)[a-z0-9]+|AIza[a-z0-9_-]+|eyJ[a-z0-9_-]+(?:\.[a-z0-9_-]+){0,2}|(?:npm_|pypi-|hf_|xapp-|pickle_|muse_)[a-z0-9_-]+|SG\.[a-z0-9_-]+(?:\.[a-z0-9_-]+)*|op://\S+)";
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)(?:^|[^a-z0-9_-]|{ESCAPE_END})({PREFIXES})")).unwrap()
});

pub fn has_token_prefix(input: &str) -> bool {
    TOKEN.is_match(input)
}

fn embeds_token(segment: &str) -> bool {
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^{PREFIXES}")).unwrap());
    let plain = segment
        .bytes()
        .all(|c| c.is_ascii_lowercase() || matches!(c, b'_' | b'-'));
    segment.match_indices(['_', '-']).any(|(at, _)| {
        PREFIX
            .captures(&segment[at + 1..])
            .is_some_and(|cap| !plain || cap.name("scoped").is_some())
    })
}

fn prefixes(text: &str, masks: &mut Masks) {
    for cap in TOKEN.captures_iter(text) {
        masks.push((cap.get(1).unwrap().range(), Mask::Secret));
    }
}

const OPAQUE: &str = r"[a-zA-Z0-9+/_=-]{32,}";

fn opaque(text: &str, masks: &mut Masks) {
    static CHUNK: LazyLock<Regex> = LazyLock::new(|| Regex::new(OPAQUE).unwrap());
    for token in CHUNK.find_iter(text) {
        let value = token.as_str();
        if let Some((name, data)) = value.split_once('=')
            && !data.trim_matches('=').is_empty()
        {
            if !identifier(name) && opaque_value(data) {
                masks.push((token.end() - data.len()..token.end(), Mask::Secret));
            }
            continue;
        }
        let before = &text[..token.start()];
        let path = value.contains('/')
            && !value.contains('=')
            && (value.starts_with('/')
                || before.ends_with(['~', '…', '.'])
                || relative_path(value, &text[token.end()..]));
        if path {
            let mut start = token.start();
            for segment in value.split('/') {
                let end = start + segment.len();
                let named_path =
                    segment.contains('-') && !segment.bytes().any(|c| c.is_ascii_uppercase());
                if embeds_token(segment)
                    || segment.len() >= 32
                        && opaque_value(segment)
                        && !segment.bytes().all(|c| c.is_ascii_hexdigit())
                        && !named_path
                {
                    masks.push((start..end, Mask::Secret));
                }
                start = end + 1;
            }
        } else if !git_oid(value) && opaque_value(value) {
            masks.push((token.range(), Mask::Secret));
        }
    }
}

fn relative_path(value: &str, suffix: &str) -> bool {
    if value.contains('+') {
        return false;
    }
    !value.bytes().any(|c| c.is_ascii_uppercase())
        || value.matches('/').count() >= 2
            && (suffix.starts_with('.')
                || value
                    .split('/')
                    .any(|s| !s.is_empty() && !s.bytes().any(|c| c.is_ascii_digit())))
}

fn git_oid(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn opaque_value(value: &str) -> bool {
    let identifier = value.contains('_')
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_');
    !identifier
        && !uuid_shape(value)
        && (value.bytes().any(|c| c.is_ascii_digit())
            && value.bytes().any(|c| c.is_ascii_alphabetic())
            || value.bytes().any(|c| c.is_ascii_uppercase())
                && value.bytes().any(|c| c.is_ascii_lowercase()))
}

fn uuid_shape(value: &str) -> bool {
    value.len() == 36
        && value.split('-').map(str::len).eq([8, 4, 4, 4, 12])
        && value.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
}

pub const WORD: &str = r#"(?:'[^']*'|"[^"]*"|[^\s'"\\;&|<>])+"#;

const ENV_SUFFIX: &str =
    r#"(?:pass|pwd|auth(?:orization)?|cred|credentials?)(?:_[a-z0-9_]+)?['"]?[ \t]*=[ \t]*"#;
const SPACED_SUFFIX: &str = r"(?:_authToken|secret_access_key)[ \t]+";
const BARE_KEY: &str = r"(?:api[_-]?key|basic)[ \t]+";
const VALUE_LINKS: &str = r"(?:(?:is\b|was\b|[:=])[ \t]*)*";
struct CredentialPattern {
    key: Regex,
    pair: Regex,
}

impl CredentialPattern {
    fn new(key: &str) -> Self {
        Self {
            key: Regex::new(&format!("(?i){key}")).expect("credential name"),
            pair: Regex::new(&format!("(?i)({key})({WORD})")).expect("credential value"),
        }
    }
}

static USERPASS: LazyLock<CredentialPattern> = LazyLock::new(|| {
    CredentialPattern::new(r#"(?:^|[\s;&|])(?:-u[ \t]*|--user(?:[ \t]*=[ \t]*|[ \t]+))"#)
});
static ENV_VALUE: LazyLock<CredentialPattern> =
    LazyLock::new(|| CredentialPattern::new(&format!(r"\b[a-z0-9_]*{ENV_SUFFIX}")));
static PROSE: LazyLock<CredentialPattern> = LazyLock::new(|| {
    CredentialPattern::new(&format!(
        r#"(?:\b(?:password|passwd|secret|token|passphrase)\b(?:[ \t]+|[ \t]*[:=][ \t]*)|\b(?:pw|api[ _-]?key)\b(?:[ \t]*[:=][ \t]*|[ \t]+(?:is|was)\b[ \t]*)|(?:비밀번호|비번)[ \t]*[는은:=][ \t]*|(?:비밀값|암호|인증키|토큰)[ \t]*[:=][ \t]*){VALUE_LINKS}"#,
    ))
});
static FLAGS: LazyLock<CredentialPattern> = LazyLock::new(|| {
    CredentialPattern::new(
        r#"(?:^|[\s;&|])--(?:key|password|passwd|token|api[_-]?key|secret|client[_-]secret|cookie)(?:[ \t]*=[ \t]*|[ \t]+)"#,
    )
});
static POSITIONAL: LazyLock<CredentialPattern> = LazyLock::new(|| {
    CredentialPattern::new(&format!(
        r#"\b(?:htpasswd[ \t]+-b[ \t]+{WORD}[ \t]+{WORD})[ \t]+"#
    ))
});
static SPACED: LazyLock<CredentialPattern> =
    LazyLock::new(|| CredentialPattern::new(&format!(r"\b[a-z0-9_]*{SPACED_SUFFIX}")));
static USERINFO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)(?:{ESCAPE_END})?([a-z][a-z0-9+.-]*://)([^\s/?#'"<>]*)@"#
    ))
    .expect("URL userinfo")
});
static QUERY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)([?&](?:x-amz-[a-z0-9-]+|sig(?:nature)?|token|key|api[_-]?key|secret|password|passwd|access[_-]?token)=)([^&#\s'"<>]*)"#).expect("signed URL query")
});

static ASSIGNMENTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)\b(?:{SECRET_KEY}|cookie)['"]?[ \t]*[:=][ \t]*"#
    ))
    .unwrap()
});
static BEARER_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)(\b|{ESCAPE_END}){BEARER}")).unwrap());

fn urls(text: &str, masks: &mut Masks) {
    for cap in USERINFO.captures_iter(text) {
        let info = cap.get(2).unwrap();
        if info.as_str().is_empty()
            || info
                .as_str()
                .split_once(':')
                .is_some_and(|(_, pwd)| pwd.starts_with('{') && pwd.ends_with('}'))
        {
            continue;
        }
        let mut range = info.range();
        let scheme = &cap[1];
        if scheme.eq_ignore_ascii_case("postgres://")
            || scheme.eq_ignore_ascii_case("postgresql://")
        {
            let Some((user, _)) = info.as_str().split_once(':') else {
                continue;
            };
            range.start += user.len() + 1;
        }
        masks.push((range, Mask::UserInfo));
    }
    for cap in QUERY.captures_iter(text) {
        masks.push((cap.get(2).unwrap().range(), Mask::Secret));
    }
}

fn private_keys(text: &str, masks: &mut Masks) {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?imsR)-----BEGIN [a-z0-9 ]+-----(?:.*?-----END [a-z0-9 ]+-----|(?:\r?\n[a-z0-9+/=]+$)*)").unwrap()
    });
    masks.extend(BLOCK.find_iter(text).map(|m| (m.range(), Mask::Secret)));
}

fn has_auth_token(value: &str) -> bool {
    value.contains(char::is_alphanumeric)
        || value
            .bytes()
            .filter(|c| b"._~+/-".contains(c))
            .nth(1)
            .is_some()
}

fn bearer(text: &str, masks: &mut Masks) {
    static VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"{}(?P<token>(?:{BEARER}|\S)+)",
            BEARER_PREFIX.as_str()
        ))
        .unwrap()
    });
    static ESCAPE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!("^{ESCAPE_END}")).unwrap());
    for cap in VALUE.captures_iter(text) {
        if !has_auth_token(&cap["token"]) {
            continue;
        }
        let value = cap.get(0).unwrap();
        let mut range = value.range();
        if value.as_str().starts_with(['\\', '\x1b'])
            && let Some(prefix) = ESCAPE.find(value.as_str())
        {
            range.start += prefix.len();
        }
        let label = text[range.clone()].trim_end_matches(['.', ',', '?', ')']);
        if label.eq_ignore_ascii_case("Bearer token") || label.eq_ignore_ascii_case("Bearer JWT") {
            continue;
        }
        masks.push((range, Mask::Bearer));
    }
}

fn identifier(name: &str) -> bool {
    let key = name.trim_end_matches([' ', '\t', '\r', '\n', '=', ':', '\'', '"']);
    key.get(key.len().saturating_sub(3)..)
        .is_some_and(|suffix| {
            suffix.eq_ignore_ascii_case("_id") || suffix.eq_ignore_ascii_case("-id")
        })
}

fn header_fields(text: &str, masks: &mut Masks) {
    headers::collect(text, masks);
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r#"(?i)(?:^|[{{,\s])(?:["'](?:authorization|(?:set-)?cookie)["'][ \t]*:[ \t]*|(?:authorization|(?:set-)?cookie)[ \t]*=[ \t]*)({QUOTED}|[^\s]+)"#)).unwrap()
    });
    for cap in FIELD.captures_iter(text) {
        masks.push((cap.get(1).unwrap().range(), Mask::Header));
    }
}

fn wrapped_value(line: &str, key: &str, value: &str) -> Option<(usize, Mask)> {
    if !key.contains('=') || key.contains(['"', '\'']) || !line.contains(['"', '\'']) {
        return None;
    }
    let quote = card::open_quote(line)?;
    let rest = value.split(['\r', '\n']).next()?;
    let mut chars = rest.char_indices();
    let mut end = rest.len();
    while let Some((at, c)) = chars.next() {
        if c == quote {
            end = at;
            break;
        }
        if c == '\\' && quote == '"' {
            chars.next();
        }
    }
    let command = line.trim_end_matches(quote).trim();
    let shell = command.ends_with(" -c") || command.starts_with("ssh ");
    let kind = if shell || !rest[..end].contains(char::is_whitespace) {
        Mask::Argument
    } else {
        Mask::Secret
    };
    Some((end, kind))
}

fn assignments(text: &str, masks: &mut Masks) {
    if !text.contains(['=', ':']) {
        return;
    }
    static LIST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-|#*>+]+(?:\s|$)").unwrap());
    for key in ASSIGNMENTS.find_iter(text) {
        let name = key
            .as_str()
            .trim_end_matches([' ', '\t', '=', ':', '\'', '"']);
        if identifier(name) || is_cookie_header_name(name) {
            continue;
        }
        let line = text[..key.start()].rsplit('\n').next().unwrap_or_default();
        let tail = &text[key.end()..];
        let value = if let Some(next) = tail
            .strip_prefix("\r\n")
            .or_else(|| tail.strip_prefix('\n'))
        {
            let next = next.trim_start_matches([' ', '\t']);
            if line.trim_start().starts_with('#') || LIST.is_match(next) {
                continue;
            }
            next
        } else {
            tail
        };
        if value.starts_with('&') && key.as_str().contains(':') && line.contains('(')
            || line.ends_with(['?', '&'])
                && key.as_str().contains('=')
                && QUERY
                    .find(&text[key.start() - 1..])
                    .is_some_and(|m| m.start() == 0)
        {
            continue;
        }
        let start = text.len() - value.len();
        if start == key.end()
            && let Some((len, kind)) = wrapped_value(line, key.as_str(), value)
        {
            if len != 0 {
                masks.push((start..start + len, kind));
            }
            continue;
        }
        let Some(found) = ASSIGNMENT_VALUE.find(value) else {
            continue;
        };
        let mut end = start + found.len();
        if value.starts_with(['{', '[']) {
            let mut stream =
                serde_json::Deserializer::from_str(value).into_iter::<serde::de::IgnoredAny>();
            if let Some(Ok(_)) = stream.next() {
                end = start + stream.byte_offset();
            }
        }
        masks.push((start..end, Mask::Argument));
    }
}

fn pairs(text: &str, rule: &CredentialPattern, masks: &mut Masks) {
    for cap in rule.pair.captures_iter(text) {
        let value = cap.get(2).unwrap();
        let key = cap[1].trim();
        let start = cap.get(1).unwrap().start();
        let before = &text[..start];
        let plain_word = value.as_str().bytes().all(|c| c.is_ascii_lowercase());
        let article = before.split_whitespace().next_back().is_some_and(|word| {
            ["a", "an", "the", "this", "that", "which"]
                .iter()
                .any(|a| word.eq_ignore_ascii_case(a))
        });
        if identifier(key)
            || !key.starts_with('-')
                && (before.ends_with(['=', '-']) || masks.iter().any(|(r, _)| r.contains(&start)))
            || key.eq_ignore_ascii_case("basic") && (plain_word || !has_auth_token(value.as_str()))
            || key.eq_ignore_ascii_case("token")
                && (plain_word && article
                    || ["or", "and", "·"]
                        .iter()
                        .any(|word| value.as_str().eq_ignore_ascii_case(word)))
            || key.trim_end_matches('=').eq_ignore_ascii_case("--cookie")
                && masks.iter().any(|(r, _)| value.range().contains(&r.start))
        {
            continue;
        }
        masks.push((value.range(), Mask::Argument));
    }
}

fn short_options(text: &str, mut emit: impl FnMut(regex::Match<'_>)) {
    static SHORT: LazyLock<[(Regex, Regex); 3]> = LazyLock::new(|| {
        [
            (r"\b(?:mysql(?:admin|dump)?|mariadb)\b", r"[ \t]-p"),
            (
                r"\b(?:sshpass|mongo|mongosh|(?:docker|podman)[ \t]+login)\b",
                r"[ \t]-p[ \t]*",
            ),
            (r"\bredis-cli\b", r"[ \t]-a[ \t]*"),
        ]
        .map(|(context, option)| (Regex::new(context).unwrap(), Regex::new(option).unwrap()))
    });
    for (context, option) in SHORT.iter() {
        for key in option.find_iter(text) {
            let prefix = text[..key.start()]
                .rsplit(['\r', '\n', ';', '&', '|', ')'])
                .next()
                .unwrap();
            if context.is_match(prefix) {
                emit(key);
            }
        }
    }
}

fn options(text: &str, masks: &mut Masks) {
    static ARGUMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^{WORD}")).unwrap());
    short_options(text, |key| {
        if let Some(value) = ARGUMENT.find(&text[key.end()..]) {
            masks.push((key.end()..key.end() + value.len(), Mask::Argument));
        }
    });
    for cap in USERPASS.pair.captures_iter(text) {
        if cap[2].contains(':') {
            masks.push((cap.get(2).unwrap().range(), Mask::Argument));
        }
    }
    for rule in [&*FLAGS, &*POSITIONAL] {
        pairs(text, rule, masks);
    }
}

static BARE: LazyLock<CredentialPattern> = LazyLock::new(|| {
    CredentialPattern::new(&format!(
        r"\b(?:api[_-]?key[ \t]+{VALUE_LINKS}|basic[ \t]+)"
    ))
});

type Rule = (&'static str, fn(&str, &mut Masks));
const RULES: &[Rule] = &[
    (r"-----begin", private_keys),
    (r"authorization|cookie|curl", header_fields),
    (r"@|[?&]", urls),
    (
        r"passw|pwd|credential|token|secret|database_url|key",
        assignments,
    ),
    (ENV_SUFFIX, |text, masks| pairs(text, &ENV_VALUE, masks)),
    (SPACED_SUFFIX, |text, masks| pairs(text, &SPACED, masks)),
    (BARE_KEY, |text, masks| pairs(text, &BARE, masks)),
    (
        r#"(?:password|passwd|secret|token)(?:[ \t]|[:=](?:[ \t:=]|is|was|[^\s'"]*['"]))|passphrase|pw|api[ _-]?key|비밀|비번|암호|인증키|토큰"#,
        |text, masks| pairs(text, &PROSE, masks),
    ),
    (r"bearer", bearer),
    (r"--|-u|-p|-a|-b", options),
    (PREFIXES, prefixes),
    (OPAQUE, opaque),
];

fn secret_masks(text: &str) -> Masks {
    static RULE_INDEX: LazyLock<RegexSet> = LazyLock::new(|| {
        regex::RegexSetBuilder::new(RULES.iter().map(|(pattern, _)| pattern))
            .case_insensitive(true)
            .build()
            .unwrap()
    });
    let mut masks = Vec::new();
    registered_values(text, &mut masks);
    if !RULE_INDEX.is_match(text) {
        return masks;
    }
    for i in RULE_INDEX.matches(text).iter() {
        RULES[i].1(text, &mut masks);
    }
    masks.retain(|(range, kind)| !range.is_empty() && &text[range.clone()] != kind.replacement());
    masks
}

pub fn shell_credential_name(key: &str) -> bool {
    ENV_VALUE.key.is_match(key) || ASSIGNMENTS.is_match(key)
}

pub fn credential_syntax(text: &str) -> (bool, bool) {
    let env = ENV_VALUE.key.find(text);
    let labeled = [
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
    .any(|key| text.contains(key))
        || env.is_some();
    (
        labeled,
        env.is_some_and(|key| text[key.end()..].trim().is_empty()),
    )
}

use crate::utils::format::{normalize_line_separators, normalize_whitespace};

pub mod history;

pub fn author_name(name: &str, id: impl std::fmt::Display) -> String {
    let base = if name.trim().is_empty() {
        format!("user {id}")
    } else {
        name.to_owned()
    };
    let sanitized = base
        .chars()
        .map(|ch| match ch {
            '[' | '{' => '(',
            ']' | '}' => ')',
            _ => ch,
        })
        .collect::<String>();
    normalize_whitespace(&sanitized)
}

pub fn display_name<'a>(
    nick: Option<&'a str>,
    global_name: Option<&'a str>,
    username: &'a str,
) -> &'a str {
    [nick, global_name]
        .into_iter()
        .flatten()
        .find(|name| !name.trim().is_empty())
        .unwrap_or(username)
}

pub fn idle(name: &str, author: &str, body: &str) -> String {
    framed(name, author, "", body)
}

fn framed(name: &str, author: &str, tag: &str, body: &str) -> String {
    let prefix = format!("[User: {} (ID: {author}){tag}]", author_name(name, author));
    let body = normalize_line_separators(body);
    if body.is_empty() {
        prefix
    } else if body.contains('\n') {
        format!("{prefix}\n{body}")
    } else {
        format!("{prefix} {body}")
    }
}

pub fn preserved_decision_body(
    event: &crate::db::decisions::DecisionProvenance,
    name: &str,
    body: &str,
) -> Option<String> {
    use crate::db::decisions::EventKind;
    if event.kind() != EventKind::Opinion || !event.approves(body) || body.is_empty() {
        return None;
    }
    let author = event.actor_id().to_string();
    let prefix = format!("[User: {} (ID: {author})]", author_name(name, &author));
    let gap = if body.contains(['\n', '\r']) {
        '\n'
    } else {
        ' '
    };
    Some(format!("{prefix}{gap}{body}"))
}

const JOINED: &str = "앞서 받은 요청과 아래 글에 모두 답해 주세요.\n";

pub fn joined_body(body: &str) -> String {
    format!("{JOINED}{body}")
}

pub fn plain_inject(_source: &str, author: &str, name: &str, nonce: &str, body: &str) -> String {
    let tag = if is_nonce(nonce) {
        format!(" · {nonce}")
    } else {
        String::new()
    };
    framed(name, author, &tag, body)
}

fn is_nonce(text: &str) -> bool {
    text.len() == 8 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn author_and_body(framed: &str) -> Option<(std::num::NonZeroU64, &str)> {
    let (header, body) = framed.strip_prefix("[User: ")?.split_once(']')?;
    let (who, nonce) = untagged(header);
    let (_, author) = who.strip_suffix(')')?.rsplit_once(" (ID: ")?;
    let body = body.strip_prefix([' ', '\n']).unwrap_or(body);
    let body = if nonce.is_empty() {
        body
    } else {
        body.strip_prefix(JOINED).unwrap_or(body)
    };
    Some((author.parse().ok()?, body))
}

pub fn untagged(inner: &str) -> (&str, &str) {
    match inner.rsplit_once(" · ") {
        Some((who, nonce)) if who.ends_with(')') && is_nonce(nonce) => (who, nonce),
        _ => (inner, ""),
    }
}

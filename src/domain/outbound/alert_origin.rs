use std::borrow::Cow;
use std::sync::OnceLock;

const OPERATIONAL_ALERT_ORIGIN_LITERAL: &str = "[origin=operational_alert]";

pub fn encode_origin_marker(literal: &str) -> String {
    literal
        .bytes()
        .flat_map(|byte| {
            (0..8).rev().map(move |shift| {
                if (byte >> shift) & 1 == 1 {
                    '\u{200C}'
                } else {
                    '\u{200B}'
                }
            })
        })
        .collect()
}

fn hidden_operational_alert_origin_marker() -> &'static str {
    static MARKER: OnceLock<String> = OnceLock::new();
    MARKER.get_or_init(|| encode_origin_marker(OPERATIONAL_ALERT_ORIGIN_LITERAL))
}

fn markdown_prefix(text: &str) -> (&str, &str) {
    if let Some((token, body)) = text.trim_start_matches(' ').split_once(' ')
        && (matches!(
            token,
            "#" | "##" | "###" | "-#" | "-" | "*" | "+" | ">" | ">>>"
        ) || token
            .strip_suffix('.')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
    {
        return text.split_at(text.len() - body.len());
    }
    ("", text)
}

fn marked_content(text: &str, suffix: &str) -> String {
    let (prefix, body) = markdown_prefix(text);
    format!(
        "{prefix}{}{body}{suffix}",
        hidden_operational_alert_origin_marker()
    )
}

pub fn mailbox_content(part: &str, nonce: &str) -> String {
    marked_content(part, &encode_origin_marker(nonce))
}

pub fn legacy_mailbox_content(text: &str) -> String {
    format!(
        "{}{}",
        hidden_operational_alert_origin_marker(),
        strip_operational_alert_origin(text).0
    )
}

pub fn prepend_operational_alert_origin(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.starts_with(hidden_operational_alert_origin_marker())
        || trimmed.starts_with(OPERATIONAL_ALERT_ORIGIN_LITERAL)
    {
        trimmed.to_string()
    } else {
        format!("{}{}", hidden_operational_alert_origin_marker(), trimmed)
    }
}

pub fn prepend_inline_operational_alert_origin(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || strip_operational_alert_origin(trimmed).1 {
        return trimmed.to_string();
    }
    marked_content(trimmed, "")
}

pub fn strip_operational_alert_origin<'a>(text: &'a str) -> (Cow<'a, str>, bool) {
    let (prefix, body) = markdown_prefix(text);
    if let Some(rest) = body.strip_prefix(hidden_operational_alert_origin_marker()) {
        let stripped = if prefix.is_empty() {
            Cow::Borrowed(rest)
        } else {
            Cow::Owned(format!("{prefix}{rest}"))
        };
        return (stripped, true);
    }
    if let Some(rest) = body.strip_prefix(OPERATIONAL_ALERT_ORIGIN_LITERAL) {
        return (Cow::Owned(format!("{prefix}{}", rest.trim_start())), true);
    }
    (Cow::Borrowed(text), false)
}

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

pub fn mailbox_content(part: &str, nonce: &str) -> String {
    format!(
        "{}{part}{}",
        hidden_operational_alert_origin_marker(),
        encode_origin_marker(nonce)
    )
}

pub fn notice(body: &str) -> String {
    format!("{}\n### {body}", hidden_operational_alert_origin_marker())
}

pub fn retry_notice(text: &str) -> bool {
    matches!(
        notice_body(text).and_then(|s| s.lines().next()),
        Some("모델 확인" | "로그인 필요" | "사용 한도")
    )
}

pub fn notice_body(text: &str) -> Option<&str> {
    text.strip_prefix(hidden_operational_alert_origin_marker())?
        .strip_prefix("\n### ")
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
    if strip_operational_alert_origin(trimmed).1 {
        return trimmed.to_string();
    }
    match trimmed.strip_prefix("-# ") {
        Some(body) => format!("-# {}{body}", hidden_operational_alert_origin_marker()),
        None => prepend_operational_alert_origin(trimmed),
    }
}

pub fn strip_operational_alert_origin<'a>(text: &'a str) -> (Cow<'a, str>, bool) {
    if let Some(body) = text.strip_prefix("-# ") {
        let (body, marked) = strip_operational_alert_origin(body);
        if marked {
            return (Cow::Owned(format!("-# {body}")), true);
        }
    }
    if let Some(rest) = text.strip_prefix(hidden_operational_alert_origin_marker()) {
        return (Cow::Borrowed(rest), true);
    }

    if let Some(rest) = text.strip_prefix(OPERATIONAL_ALERT_ORIGIN_LITERAL) {
        return (Cow::Owned(rest.trim_start().to_string()), true);
    }

    (Cow::Borrowed(text), false)
}

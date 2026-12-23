use serde_json::Value;

pub(crate) fn is_codex_quota_code(value: &str) -> bool {
    [
        "usage_limit_exceeded",
        "usageLimitExceeded",
        "usage_limit_reached",
        "usageLimitReached",
    ]
    .into_iter()
    .any(|code| value.eq_ignore_ascii_case(code))
}

pub(crate) fn task_complete_error(payload: &Value) -> Option<(String, String)> {
    if payload["type"] != "task_complete" {
        return None;
    }
    let raw = &payload["error"];
    let info = payload
        .get("codex_error_info")
        .filter(|value| !value.is_null())
        .unwrap_or(&raw["codex_error_info"]);
    let codes = [
        info.as_str(),
        info["type"].as_str(),
        info["code"].as_str(),
        info.as_object()
            .filter(|fields| fields.len() == 1)
            .and_then(|fields| fields.keys().next().map(String::as_str)),
        raw["code"].as_str(),
        raw["type"].as_str(),
    ];
    let codes = || {
        codes
            .into_iter()
            .flatten()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let code = codes()
        .find(|value| is_codex_quota_code(value))
        .or_else(|| codes().next())
        .unwrap_or_default();
    let message = raw
        .as_str()
        .or_else(|| raw["message"].as_str())
        .or_else(|| payload["message"].as_str());
    if code.is_empty()
        && (raw.is_null()
            || raw == &Value::Bool(false)
            || message.is_some_and(|text| text.trim().is_empty()))
    {
        return None;
    }
    let reset = raw["resets_at"]
        .as_i64()
        .or_else(|| payload["resets_at"].as_i64())
        .filter(|time| *time > 0);
    let message = message
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Codex did not complete the turn");
    Some((
        reset.map_or_else(
            || message.to_owned(),
            |time| format!("{message} ({{\"resets_at\":{time}}})"),
        ),
        code.to_owned(),
    ))
}

pub(crate) const TEMPORARY_USAGE_LIMIT_MARKER: &str = "not your usage limit";

pub(crate) fn has_account_quota_marker(lowercase_message: &str) -> bool {
    if lowercase_message.contains(TEMPORARY_USAGE_LIMIT_MARKER) {
        return false;
    }
    [
        "quota exceeded",
        "quota exhausted",
        "exceeded your current quota",
        "insufficient_quota",
        "resource_exhausted",
        "usage limit",
        "you've hit your limit",
        "quota has been exceeded",
    ]
    .iter()
    .any(|marker| lowercase_message.contains(marker))
}

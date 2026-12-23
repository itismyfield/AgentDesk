use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub(crate) fn claude_result_error(row: &Value) -> Option<String> {
    if row["type"] != "result" || row["is_error"] != true {
        return None;
    }
    Some(
        row["errors"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("; ")
            })
            .filter(|text| !text.is_empty())
            .or_else(|| row["result"].as_str().map(String::from))
            .unwrap_or_else(|| "Unknown error".to_owned()),
    )
}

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

const TEMPORARY_USAGE_LIMIT_MARKER: &str = "not your usage limit";

pub(crate) fn has_account_quota_marker(diagnostic: &str) -> bool {
    static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)\b(?:
            insufficient\s+quota|resource\s+exhausted
            | (?:quota|(?:usage|session|weekly|monthly|account|spending)\s+limits?
                |(?:your|account(?:'s)?|organization(?:'s)?)\s+rate\s+limits?)
              \s+(?:(?:has\s+been|is|was)\s+)?(?:exceeded|exhausted|reached|depleted)
            | (?:exceed(?:ed)?|hit|reached|exhausted)\s+
              (?:your\s+(?:rate\s+)?limits?
                |(?:your|the)\s+(?:(?:current\s+)?quota
                  |(?:[a-z0-9]+\s+){0,4}usage\s+limits?
                  |(?:account(?:'s)?|organization(?:'s)?|session|weekly|monthly|spending)\s+limits?
                  |(?:account|organization)(?:'s)?\s+rate\s+limits?))
            | rate\s+limit\s+exceeded\s+for\s+(?:your|this)\s+(?:account|organization)
        )\b",
        )
        .expect("valid provider account limit pattern")
    });
    diagnostic
        .to_ascii_lowercase()
        .replace(['_', '-'], " ")
        .replace('’', "'")
        .split(TEMPORARY_USAGE_LIMIT_MARKER)
        .any(|part| {
            LIMIT.find_iter(part).any(|hit| {
                !part[..hit.start()]
                    .split_whitespace()
                    .next_back()
                    .is_some_and(|word| word == "not" || word.ends_with("n't"))
            })
        })
}

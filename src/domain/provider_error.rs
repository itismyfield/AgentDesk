use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

pub(crate) fn claude_result_error(row: &Value) -> Option<(String, FailureEvidence)> {
    if row["type"] != "result" || row["is_error"] != true {
        return None;
    }
    let message = row["errors"]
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
        .unwrap_or_else(|| "Unknown error".to_owned());
    let failure = FailureEvidence::from_record(row, |has| has(&message));
    Some((message, failure))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureCause {
    Limit,
    Model,
    Authentication,
    Connection,
    Conversation,
    Safety,
    Other,
}

impl FailureCause {
    pub(crate) fn from_code(code: &str) -> Self {
        match code {
            "context_window_exceeded"
            | "contextWindowExceeded"
            | "context_length_exceeded"
            | "contextLengthExceeded" => Self::Conversation,
            "rate_limit" => Self::Limit,
            "model_not_found" => Self::Model,
            "authentication_failed"
            | "oauth_org_not_allowed"
            | "cloud_credential_error"
            | CODEX_UNAUTHORIZED => Self::Authentication,
            _ if is_codex_safety_block(code) => Self::Safety,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailureEvidence {
    Recorded(FailureCause),
    Diagnostic(FailureCause),
    Excluded,
}

impl FailureEvidence {
    fn from_record(row: &Value, diagnostic: impl Fn(fn(&str) -> bool) -> bool) -> Self {
        if row["isSidechain"] == true || row["message"]["stop_reason"] == "refusal" {
            return Self::Excluded;
        }
        let code = row["error"].as_str().unwrap_or_default();
        let cause = FailureCause::from_code(code);
        if cause != FailureCause::Other {
            Self::Recorded(cause)
        } else if diagnostic(is_prompt_too_long_message) {
            Self::Diagnostic(FailureCause::Conversation)
        } else if diagnostic(has_account_quota_marker) {
            Self::Diagnostic(FailureCause::Limit)
        } else if has_connection_failure_marker(code) || diagnostic(has_connection_failure_marker) {
            Self::Diagnostic(FailureCause::Connection)
        } else {
            Self::Diagnostic(FailureCause::Other)
        }
    }

    pub(crate) fn terminal(previous: Option<Self>, closing: Option<Self>) -> Option<Self> {
        match (previous, closing) {
            (_, Some(Self::Recorded(_) | Self::Excluded)) => closing,
            (Some(Self::Recorded(_) | Self::Diagnostic(FailureCause::Limit)), _)
            | (_, Some(Self::Diagnostic(FailureCause::Other))) => previous.or(closing),
            _ => closing.or(previous),
        }
    }
}

pub(crate) fn claude_failure(row: &Value) -> Option<FailureEvidence> {
    match row["type"].as_str()? {
        "assistant"
            if row["message"]["stop_reason"] == "refusal"
                || row["isApiErrorMessage"] == true
                || (row["isApiErrorMessage"].is_null()
                    && row["error"].as_str().is_some_and(|code| !code.is_empty())) =>
        {
            Some(FailureEvidence::from_record(row, |has| {
                row["message"]["content"].as_array().is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block["type"] == "text" && block["text"].as_str().is_some_and(has)
                    })
                })
            }))
        }
        "result" => claude_result_error(row).map(|(_, failure)| failure),
        _ => None,
    }
}

const CODEX_UNAUTHORIZED: &str = "unauthorized";

pub fn is_prompt_too_long_message(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("prompt is too long")
        || lower.contains("prompt too long")
        || lower.contains("context_length_exceeded")
        || lower.contains("conversation too long")
        || lower.contains("context window")
}

fn is_codex_quota_code(value: &str) -> bool {
    [
        "usage_limit_exceeded",
        "usageLimitExceeded",
        "usage_limit_reached",
        "usageLimitReached",
    ]
    .into_iter()
    .any(|code| value.eq_ignore_ascii_case(code))
}

fn is_codex_safety_block(code: &str) -> bool {
    matches!(
        code,
        "cyberPolicy"
            | "cyber_policy"
            | "bioPolicy"
            | "bio_policy"
            | "misalignmentPolicyViolation"
            | "misalignment_policy_violation"
    )
}

pub(crate) fn task_complete_error(payload: &Value) -> Option<(String, String, FailureCause)> {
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
    let status = info.as_object().and_then(|fields| {
        fields
            .values()
            .find_map(|detail| detail["http_status_code"].as_u64())
    });
    let message = raw
        .as_str()
        .or_else(|| raw["message"].as_str())
        .or_else(|| payload["message"].as_str());
    if codes().next().is_none()
        && (raw.is_null()
            || raw == &Value::Bool(false)
            || message.is_some_and(|text| text.trim().is_empty()))
    {
        return None;
    }
    let code = codes()
        .find(|value| is_codex_quota_code(value) || has_account_quota_marker(value))
        .or_else(|| (status == Some(401)).then_some(CODEX_UNAUTHORIZED))
        .or_else(|| codes().find(|value| is_codex_safety_block(value)))
        .or_else(|| codes().find(|value| FailureCause::from_code(value) != FailureCause::Other))
        .or_else(|| codes().next())
        .unwrap_or_default();
    let diagnostic = format!("{} {code}", message.unwrap_or_default());
    let cause = FailureCause::from_code(code);
    let cause = if cause != FailureCause::Other {
        cause
    } else if is_prompt_too_long_message(&diagnostic) {
        FailureCause::Conversation
    } else if has_account_quota_marker(&diagnostic)
        || diagnostic
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .any(is_codex_quota_code)
    {
        FailureCause::Limit
    } else if status.is_none() && codes().chain(message).any(has_connection_failure_marker) {
        FailureCause::Connection
    } else {
        FailureCause::Other
    };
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
        cause,
    ))
}

fn has_connection_failure_marker(diagnostic: &str) -> bool {
    let text = diagnostic.to_ascii_lowercase();
    let codex = "connection failed: error sending request";
    text.contains("econnrefused") || text.contains("connection refused") || text.contains(codex)
}

const TEMPORARY_USAGE_LIMIT_MARKER: &str = "not your usage limit";

pub(crate) fn has_account_quota_marker(diagnostic: &str) -> bool {
    static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?x)\b(?:
            insufficient\s+quota|resource\s+exhausted
            | the\s+provider\s+rate\s+limit\s+was\s+reached
            | you've\s+hit\s+your\s+5\s+hour\s+limit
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

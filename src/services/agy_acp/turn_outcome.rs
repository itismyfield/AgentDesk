// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityTurnOutcome.ts

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension};

use super::dialect::Dialect;
use super::rpc::{AUTH_REQUIRED, QUOTA_EXCEEDED, RESOURCE_NOT_FOUND, RpcError};
use super::session_files::{managed_path, open_read_only};
use super::wire::StopReason;
use crate::domain::provider_error::{FailureCause, has_account_quota_marker};

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const ERROR_STEP_TYPE: i64 = 17;
pub const PLANNER_RESPONSE_STEP_TYPE: i64 = 15;
pub const MAX_ERROR_PAYLOAD_BYTES: usize = 16_384;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static pattern")
}

const DURATION: &str = r"((?:\d+(?:\.\d+)?(?:ns|us|µs|μs|ms|h|m|s))+)";
static STATUS_ERROR: LazyLock<Regex> =
    LazyLock::new(|| re(r"([A-Z_]+) \(code (\d{3})\): (\P{Cc}+)"));
static API_ERROR_START: LazyLock<Regex> = LazyLock::new(|| re(r"Error (\d{3}), Message: "));
static API_STATUS: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:[A-Z_]+|\d{3}[^,\n]*)"));
static QUOTA_EXHAUSTED: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\breason"?\s*:\s*"?QUOTA_EXHAUSTED\b"#));
static INVALID_THINKING_SIGNATURE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\bmessages\.\d+\.content\.\d+(?:\.thinking\.signature: Field required|: Invalid `signature` in `thinking` block)",
    )
});
static SAFETY_BLOCKED: LazyLock<Regex> =
    LazyLock::new(|| re(r"response attempt was blocked by content safety filters"));
static GENERATION_ERROR_BODY: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i-u:^(?:(?:api\s+)?error\s*[:\-]\s*)?(?:the\s+)?(?:response\s+encountered\s+a\s+generation\s+error|output\s+retries\s+exhausted(?:\s+after\s+\d+\s+attempts?)?|failed\s+to\s+generate(?:\s+a)?\s+response)(?:[.!:]|\s*\([^)]*\)|\s*:[^\n]*)?$)",
    )
});
static GENERATION_ERROR_DIAGNOSTIC: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i-u:response\s+encountered\s+a\s+generation\s+error|output\s+retries\s+exhausted|failed\s+to\s+generate(?:\s+a)?\s+response)",
    )
});
static RESET_TIMESTAMP: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\bquotaResetTimeStamp"?\s*:\s*"?([^\s\]",}]+)"#));
static RESET_DELAY: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r#"\bquotaResetDelay"?\s*:\s*"?{DURATION}[\s\]",}}]"#
    ))
});
static RETRY_DELAY: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r#"\bretryDelay"?\s*:\s*"?{DURATION}[\s\]",}}]"#)));
static RESETS_IN: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"\bResets in {DURATION}")));
static DURATION_PART: LazyLock<Regex> =
    LazyLock::new(|| re(r"(\d+(?:\.\d+)?)(ns|us|µs|μs|ms|h|m|s)"));

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastStep {
    pub step_type: i64,
    pub status: Option<i64>,
    pub payload: Vec<u8>,
    pub reached_model: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureClass {
    UsageLimit,
    ProviderError,
    PermissionError,
    SafetyBlock,
    Reported(FailureCause),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Reusable,
    Broken,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnFailure {
    pub class: FailureClass,
    pub message: String,
    pub code: Option<String>,
    pub retryable: bool,
    pub reset_at: Option<String>,
    pub verification_url: Option<String>,
    pub disposition: Disposition,
    pub resume_with: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Failed(TurnFailure),
}

impl TurnFailure {
    fn new(class: FailureClass, message: &str) -> Self {
        Self {
            class,
            message: message.to_owned(),
            code: None,
            retryable: false,
            reset_at: None,
            verification_url: None,
            disposition: Disposition::Reusable,
            resume_with: None,
        }
    }

    pub fn cause(&self) -> FailureCause {
        let code = self.code.as_deref().unwrap_or_default();
        match self.class {
            FailureClass::Reported(cause) => cause,
            FailureClass::UsageLimit => FailureCause::Limit,
            FailureClass::PermissionError => FailureCause::Authentication,
            FailureClass::SafetyBlock => FailureCause::Safety,
            _ if self.disposition == Disposition::Broken => FailureCause::Conversation,
            _ if code == UNAUTHENTICATED || code.starts_with("401") => FailureCause::Authentication,
            _ if self.retryable || code == "NOT_FOUND" || code.starts_with("404") => {
                FailureCause::Model
            }
            _ => FailureCause::Other,
        }
    }

    pub fn resets(&self) -> Option<DateTime<Utc>> {
        let at = DateTime::parse_from_rfc3339(self.reset_at.as_deref()?).ok()?;
        Some(at.to_utc())
    }

    pub fn is_generation_error(&self) -> bool {
        self.code.as_deref() == Some(GENERATION_ERROR)
    }

    pub fn retryable_routine_answer(&self) -> bool {
        self.disposition != Disposition::Broken
            && matches!(
                self.class,
                FailureClass::ProviderError
                    | FailureClass::Reported(FailureCause::Connection | FailureCause::Model)
            )
    }
}

pub fn is_generation_error_body(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty() && trimmed.len() <= 400 && GENERATION_ERROR_BODY.is_match(trimmed)
}

fn generation_error_failure() -> TurnFailure {
    TurnFailure {
        code: Some(GENERATION_ERROR.into()),
        retryable: true,
        ..TurnFailure::new(
            FailureClass::ProviderError,
            "The provider encountered a response generation error.",
        )
    }
}

pub(super) fn answer_retry_tool_blocked() -> TurnFailure {
    TurnFailure {
        code: Some(ANSWER_RETRY_TOOL_BLOCKED.into()),
        ..TurnFailure::new(
            FailureClass::ProviderError,
            "The answer-only retry attempted a tool call.",
        )
    }
}

fn api_error(text: &str) -> Option<(String, String, String)> {
    for start in API_ERROR_START.captures_iter(text) {
        let whole = start.get(0)?;
        let rest = &text[whole.end()..];
        let next_error = API_ERROR_START.find(rest).map_or(rest.len(), |m| m.start());
        let Some(at) = rest[..next_error].find(", Status: ") else {
            continue;
        };
        if at == 0 {
            continue;
        }
        let after = &rest[at + ", Status: ".len()..];
        if let Some(status) = API_STATUS.find(after) {
            return Some((
                start[1].to_owned(),
                rest[..at].to_owned(),
                status.as_str().to_owned(),
            ));
        }
    }
    let status = STATUS_ERROR.captures_iter(text).find(|caps| {
        let begin = caps.get(1).map_or(0, |m| m.start());
        !text[..begin].ends_with(|c: char| c.is_ascii_uppercase() || c == '_')
    })?;
    Some((
        status[2].to_owned(),
        status[3].to_owned(),
        status[1].to_owned(),
    ))
}

fn duration_ms(delay: &str) -> f64 {
    DURATION_PART
        .captures_iter(delay)
        .map(|part| {
            let unit = match &part[2] {
                "ns" => 1e-6,
                "us" | "µs" | "μs" => 1e-3,
                "ms" => 1.0,
                "s" => 1_000.0,
                "m" => 60_000.0,
                _ => 3_600_000.0,
            };
            part[1].parse::<f64>().unwrap_or(0.0) * unit
        })
        .sum()
}

fn resets_in(text: &str) -> Option<&str> {
    let caps = RESETS_IN.captures(text)?;
    let delay = caps.get(1)?;
    let mut next = text[delay.end()..].chars();
    let ends = match next.next() {
        None => true,
        Some('.') => !next.next().is_some_and(|c| c.is_ascii_digit()),
        Some(c) => !(c.is_ascii_alphanumeric() || c == '_'),
    };
    ends.then(|| delay.as_str())
}

fn reset_at(text: &str, now: Option<DateTime<Utc>>) -> Option<String> {
    if let Some(stamp) = RESET_TIMESTAMP
        .captures(text)
        .map(|caps| caps[1].to_owned())
        && DateTime::parse_from_rfc3339(&stamp).is_ok()
    {
        return Some(stamp);
    }
    let delay = [&*RESET_DELAY, &*RETRY_DELAY]
        .iter()
        .find_map(|pattern| pattern.captures(text).map(|caps| caps[1].to_owned()))
        .or_else(|| resets_in(text).map(str::to_owned))?;
    let ms = duration_ms(&delay);
    if ms <= 0.0 {
        return None;
    }
    let at = now? + chrono::Duration::milliseconds(ms.round() as i64);
    Some(at.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn balanced_json_object(text: &str, start: usize) -> Option<&str> {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for (offset, ch) in text[start..].char_indices() {
        if in_string {
            match ch {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&text[start..start + offset + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

fn verification_required(text: &str) -> Option<Option<String>> {
    static ERROR_JSON_START: LazyLock<Regex> = LazyLock::new(|| re(r#"\{\s*"error"\s*:"#));
    ERROR_JSON_START.find_iter(text).find_map(|found| {
        let body: Value = serde_json::from_str(balanced_json_object(text, found.start())?).ok()?;
        let error = body.get("error")?;
        let field =
            |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        if error.get("code")?.as_i64() != Some(403)
            || field(error, "status").as_deref() != Some("PERMISSION_DENIED")
        {
            return None;
        }
        error.get("details")?.as_array()?.iter().find_map(|detail| {
            let matches = field(detail, "@type").as_deref()
                == Some("type.googleapis.com/google.rpc.ErrorInfo")
                && field(detail, "domain").as_deref() == Some("cloudcode-pa.googleapis.com")
                && field(detail, "reason").as_deref() == Some("VALIDATION_REQUIRED");
            matches.then(|| {
                detail
                    .pointer("/metadata/validation_url")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        })
    })
}

pub(super) const INLINE_MEDIA: &str = "INLINE_MEDIA_BUDGET_EXCEEDED";
const GENERATION_ERROR: &str = "PROVIDER_GENERATION_ERROR";
const ANSWER_RETRY_TOOL_BLOCKED: &str = "ANSWER_RETRY_TOOL_BLOCKED";
const UNAUTHENTICATED: &str = "UNAUTHENTICATED";

impl Dialect {
    pub fn reports_classifier_refusal(self) -> bool {
        matches!(self, Self::Claude)
    }
}

fn codex_failure(info: &Value) -> Option<FailureCause> {
    if let Some(tag) = info.as_str() {
        return Some(match tag {
            "modelNotFound" => FailureCause::Model,
            "contextWindowExceeded" | "threadRollbackFailed" => FailureCause::Conversation,
            "cyberPolicy" | "misalignmentPolicyViolation" => FailureCause::Safety,
            "unauthorized" => FailureCause::Authentication,
            "usageLimitExceeded"
            | "apiKeySpendLimitExceeded"
            | "projectSpendLimitExceeded"
            | "organizationSpendLimitExceeded" => FailureCause::Limit,
            _ => return None,
        });
    }
    let tags = info.as_object()?;
    if tags.len() != 1 {
        return None;
    }
    let (name, value) = tags.iter().next()?;
    if !matches!(
        name.as_str(),
        "httpConnectionFailed"
            | "responseStreamConnectionFailed"
            | "responseStreamDisconnected"
            | "responseTooManyFailedAttempts"
    ) {
        return None;
    }
    let status = value.get("httpStatusCode")?;
    match status.as_u64() {
        Some(401) => Some(FailureCause::Authentication),
        Some(429) => None,
        Some(100..=599) => Some(FailureCause::Connection),
        None if status.is_null() => Some(FailureCause::Connection),
        _ => None,
    }
}

fn reported_failure(dialect: Dialect, session: &str, error: &RpcError) -> Option<FailureCause> {
    if !error.exact {
        return None;
    }
    match (dialect, error.code) {
        (Dialect::Claude, RESOURCE_NOT_FOUND)
            if !session.is_empty() && error.data["sessionId"].as_str() == Some(session) =>
        {
            Some(FailureCause::Conversation)
        }
        (Dialect::Claude, -32603) => {
            let cause = FailureCause::from_code(error.data["errorKind"].as_str()?);
            (cause != FailureCause::Other).then_some(cause)
        }
        (Dialect::Codex, -32603) => codex_failure(error.data.get("codexErrorInfo")?),
        _ => None,
    }
}

pub(super) fn prompt_failure(
    dialect: Dialect,
    session: &str,
    baseline: Option<&PromptBaseline>,
    result: Result<&StopReason, &RpcError>,
    ended: Option<DateTime<Utc>>,
    body: Option<&str>,
) -> Option<TurnFailure> {
    if let Ok(stop) = result
        && dialect.streams()
    {
        if dialect.reports_classifier_refusal() && *stop == StopReason::Refusal {
            return Some(TurnFailure::new(
                FailureClass::SafetyBlock,
                "The provider reported a safety refusal.",
            ));
        }
        return (stop.completed() && body.is_some_and(is_generation_error_body))
            .then(generation_error_failure);
    }
    let step = baseline.and_then(|before| read_prompt_step(before, None));
    match result {
        Ok(stop) if stop.completed() => {
            turn_failure("end_turn", step.as_ref(), ended).or_else(|| {
                body.filter(|text| is_generation_error_body(text))
                    .map(|_| generation_error_failure())
            })
        }
        Ok(StopReason::Refusal) => turn_failure("refusal", step.as_ref(), ended),
        Ok(_) => None,
        Err(error) => {
            let reached_model = step.is_some_and(|step| step.reached_model);
            media_failure(&error.message, reached_model).or_else(|| match error.code {
                AUTH_REQUIRED => Some(TurnFailure {
                    code: Some(UNAUTHENTICATED.into()),
                    ..TurnFailure::new(
                        FailureClass::PermissionError,
                        "Sign in to the provider, then retry this turn.",
                    )
                }),
                QUOTA_EXCEEDED => Some(TurnFailure::new(FailureClass::UsageLimit, &error.message)),
                _ => reported_failure(dialect, session, error)
                    .map(|cause| {
                        TurnFailure::new(
                            FailureClass::Reported(cause),
                            "The provider reported a turn error.",
                        )
                    })
                    .or_else(|| {
                        has_account_quota_marker(&error.message)
                            .then(|| TurnFailure::new(FailureClass::UsageLimit, &error.message))
                    })
                    .or_else(|| {
                        GENERATION_ERROR_DIAGNOSTIC
                            .is_match(&error.message)
                            .then(generation_error_failure)
                    }),
            })
        }
    }
}

pub fn inline_media_budget_exceeded(message: &str, stderr: &str) -> bool {
    static SINGLE_REQUEST: LazyLock<Regex> =
        LazyLock::new(|| re(r"(?i-u:total inline media exceeds)"));
    static CONVERSATION: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?i-u:request inline media budget exceeded|exceeds remaining inline media budget)")
    });
    let reported = |pattern: &Regex| pattern.is_match(message) || pattern.is_match(stderr);
    !reported(&SINGLE_REQUEST) && reported(&CONVERSATION)
}

pub(super) fn media_failure(text: &str, reached_model: bool) -> Option<TurnFailure> {
    inline_media_budget_exceeded(text, "").then(|| TurnFailure {
        code: Some(INLINE_MEDIA.into()),
        disposition: Disposition::Broken,
        retryable: !reached_model,
        ..TurnFailure::new(
            FailureClass::ProviderError,
            "Antigravity conversation media limit reached.",
        )
    })
}

pub fn turn_failure(
    stop_reason: &str,
    step: Option<&LastStep>,
    now: Option<DateTime<Utc>>,
) -> Option<TurnFailure> {
    let error_text = step
        .filter(|step| step.step_type == ERROR_STEP_TYPE)
        .map(|step| {
            let bytes = &step.payload[..step.payload.len().min(MAX_ERROR_PAYLOAD_BYTES)];
            String::from_utf8_lossy(bytes).into_owned()
        });
    let refusal = stop_reason == "refusal";
    if error_text.is_none() && !refusal {
        return None;
    }
    let text = error_text.unwrap_or_default();
    let api = api_error(&text);
    if refusal || QUOTA_EXHAUSTED.is_match(&text) {
        return Some(TurnFailure {
            code: Some(api.map_or("QUOTA_EXHAUSTED".into(), |(_, _, status)| status)),
            retryable: true,
            reset_at: reset_at(&text, now),
            ..TurnFailure::new(
                FailureClass::UsageLimit,
                "You have reached your Antigravity quota for this period.",
            )
        });
    }
    if INVALID_THINKING_SIGNATURE.is_match(&text) {
        return Some(TurnFailure {
            code: Some("INVALID_THINKING_SIGNATURE".into()),
            retryable: true,
            disposition: Disposition::Broken,
            ..TurnFailure::new(
                FailureClass::ProviderError,
                "Antigravity's saved conversation can no longer be sent to the model.",
            )
        });
    }
    if let Some(verification_url) = verification_required(&text) {
        return Some(TurnFailure {
            code: Some("VALIDATION_REQUIRED".into()),
            verification_url,
            ..TurnFailure::new(
                FailureClass::PermissionError,
                "Verify your Google account, then retry this turn.",
            )
        });
    }
    if let Some(failure) = media_failure(&text, step.is_some_and(|s| s.reached_model)) {
        return Some(failure);
    }
    if SAFETY_BLOCKED.is_match(&text) {
        return Some(TurnFailure::new(
            FailureClass::SafetyBlock,
            "Antigravity's content safety filters blocked this response.",
        ));
    }
    if GENERATION_ERROR_DIAGNOSTIC.is_match(&text) {
        return Some(generation_error_failure());
    }
    let Some((http, message, status)) = api else {
        return Some(TurnFailure::new(
            FailureClass::ProviderError,
            "Antigravity stopped this turn because of an error.",
        ));
    };
    let rate_limited = http == "429" || status == "RESOURCE_EXHAUSTED";
    let transient_not_found = http == "404" && step.is_some_and(|step| step.reached_model);
    let class = if rate_limited {
        FailureClass::UsageLimit
    } else {
        FailureClass::ProviderError
    };
    Some(TurnFailure {
        code: Some(status),
        retryable: rate_limited || transient_not_found || http.parse::<u16>().unwrap_or(0) >= 500,
        reset_at: reset_at(&text, now),
        resume_with: transient_not_found.then_some("continue"),
        ..TurnFailure::new(class, message.trim())
    })
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct PromptBaseline {
    path: PathBuf,
    session: String,
    identity: Option<(u64, u64)>,
    start_index: i64,
}

#[cfg(unix)]
fn identity(meta: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn identity(_: &Metadata) -> Option<(u64, u64)> {
    None
}

fn read_steps<A>(
    path: &Path,
    read: impl FnOnce(&Connection) -> rusqlite::Result<A>,
) -> rusqlite::Result<Option<A>> {
    let connection = open_read_only(path)?;
    let has_steps = connection
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'steps'")?
        .exists([])?;
    has_steps.then(|| read(&connection)).transpose()
}

fn last_step_after(
    db: &Connection,
    index: i64,
    turn_start: i64,
) -> rusqlite::Result<Option<LastStep>> {
    let has_status = db
        .prepare("SELECT 1 FROM pragma_table_info('steps') WHERE name = 'status'")?
        .exists([])?;
    let status = if has_status { "status" } else { "NULL" };
    let sql = format!(
        "SELECT step_type, {status}, substr(step_payload, 1, ?1) FROM steps \
         WHERE idx > ?2 ORDER BY idx DESC LIMIT 1"
    );
    let row = db
        .query_row(&sql, (MAX_ERROR_PAYLOAD_BYTES as i64, index), |row| {
            let int = |at: usize| match row.get_ref(at) {
                Ok(ValueRef::Integer(value)) => Some(value),
                _ => None,
            };
            let payload = match row.get_ref(2)? {
                ValueRef::Blob(bytes) => bytes.to_vec(),
                _ => Vec::new(),
            };
            Ok((int(0), int(1), payload))
        })
        .optional()?;
    let Some((Some(step_type), status, payload)) = row else {
        return Ok(None);
    };
    let reached_model = db
        .prepare("SELECT 1 FROM steps WHERE idx > ?1 AND step_type = ?2 LIMIT 1")?
        .exists((turn_start, PLANNER_RESPONSE_STEP_TYPE))?;
    Ok(Some(LastStep {
        step_type,
        status,
        payload,
        reached_model,
    }))
}

pub fn prompt_baseline(profile: &Path, session: &str) -> Option<PromptBaseline> {
    let native = !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !native || !std::fs::symlink_metadata(profile).ok()?.is_dir() {
        return None;
    }
    let (conversations, _) = managed_path(profile, &["conversations"], false)?;
    let path = conversations.join(format!("{session}.db"));
    let session = session.to_owned();
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(PromptBaseline {
            path,
            session,
            identity: None,
            start_index: -1,
        }),
        Ok(meta) if meta.is_file() => {
            let last = |db: &Connection| {
                db.query_row("SELECT max(idx) FROM steps", [], |row| {
                    row.get::<_, Option<i64>>(0)
                })
            };
            let start_index = read_steps(&path, last).ok()?.flatten().unwrap_or(-1);
            Some(PromptBaseline {
                identity: identity(&meta),
                path,
                session,
                start_index,
            })
        }
        _ => None,
    }
}

pub fn read_prompt_step(
    baseline: &PromptBaseline,
    turn_start: Option<&PromptBaseline>,
) -> Option<LastStep> {
    let (profile, name) = (
        baseline.path.ancestors().nth(2)?,
        baseline.path.file_name()?.to_str()?,
    );
    if !std::fs::symlink_metadata(profile).ok()?.is_dir() {
        return None;
    }
    let (_, meta) = managed_path(profile, &["conversations", name], true)?;
    if baseline.identity.is_some() && identity(&meta) != baseline.identity {
        return None;
    }
    let turn_start_index = turn_start
        .filter(|turn| {
            turn.path == baseline.path
                && turn.session == baseline.session
                && turn.start_index <= baseline.start_index
                && (turn.identity.is_none() || turn.identity == baseline.identity)
        })
        .map_or(baseline.start_index, |turn| turn.start_index);
    let read = |db: &Connection| last_step_after(db, baseline.start_index, turn_start_index);
    read_steps(&baseline.path, read).ok().flatten().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> Option<DateTime<Utc>> {
        Some(
            DateTime::parse_from_rfc3339("2026-12-08T00:00:00Z")
                .unwrap()
                .to_utc(),
        )
    }

    fn steps_log(profile: &Path, rows: std::ops::RangeInclusive<i64>) -> PathBuf {
        let dir = profile.join("conversations");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s-1.db");
        let db = Connection::open(&path).unwrap();
        db.execute(
            "CREATE TABLE IF NOT EXISTS steps (idx INTEGER, step_type INTEGER, status INTEGER, step_payload BLOB)",
            [],
        )
        .unwrap();
        for idx in rows {
            let row = (idx, PLANNER_RESPONSE_STEP_TYPE, 3_i64, b"ok".to_vec());
            db.execute("INSERT INTO steps VALUES (?1, ?2, ?3, ?4)", row)
                .unwrap();
        }
        path
    }

    #[test]
    fn claude_rate_limit_gives_the_same_notice_in_both_connections() {
        use crate::domain::provider_error::claude_failure;
        use crate::services::turn_summary_line::{Footer, failure_notice, render};

        let text = "API Error: Server is temporarily limiting requests (not your usage limit)";
        let record = serde_json::json!({"type": "assistant", "isApiErrorMessage": true,
            "error": "rate_limit", "message": {"content": [{"type": "text", "text": text}]}});
        let terminal = render(claude_failure(&record).unwrap().into(), Footer::default());
        let error = RpcError {
            code: -32603,
            message: text.into(),
            data: serde_json::json!({"errorKind": "rate_limit"}),
            exact: true,
        };
        let failure = prompt_failure(Dialect::Claude, "", None, Err(&error), None, None);
        let cause = failure.map_or(FailureCause::Other, |failure| failure.cause());
        let notice = failure_notice(cause, None);
        assert!(
            notice.contains("계정 사용량 한도에 도달했어요."),
            "{notice}"
        );
        for line in notice.lines() {
            assert!(terminal.contains(line), "{terminal}");
        }
    }

    #[test]
    fn an_error_step_the_prompt_added_fails_an_end_turn() {
        let profile = tempfile::tempdir().unwrap();
        let path = steps_log(profile.path(), 0..=10);
        let baseline = prompt_baseline(profile.path(), "s-1").unwrap();
        assert_eq!(read_prompt_step(&baseline, None), None);
        let text = b"Error 429, Message: slow down, Status: RESOURCE_EXHAUSTED".to_vec();
        Connection::open(&path)
            .unwrap()
            .execute(
                "INSERT INTO steps VALUES (11, ?1, NULL, ?2)",
                (ERROR_STEP_TYPE, text),
            )
            .unwrap();
        let step = read_prompt_step(&baseline, None).unwrap();
        assert_eq!(
            (step.step_type, step.reached_model),
            (ERROR_STEP_TYPE, false)
        );
        let failure = turn_failure("end_turn", Some(&step), now()).unwrap();
        assert_eq!(failure.class, FailureClass::UsageLimit);
        let first = PromptBaseline {
            start_index: 5,
            ..baseline.clone()
        };
        assert!(
            read_prompt_step(&baseline, Some(&first))
                .unwrap()
                .reached_model
        );
        assert_eq!(prompt_baseline(profile.path(), "../s-1"), None);

        #[cfg(unix)]
        {
            let elsewhere = tempfile::tempdir_in(profile.path()).unwrap();
            std::fs::rename(steps_log(elsewhere.path(), 0..=11), &path).unwrap();
            assert_eq!(read_prompt_step(&baseline, None), None);

            let fresh = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(fresh.path().join("conversations")).unwrap();
            let baseline = prompt_baseline(fresh.path(), "s-1").unwrap();
            let foreign = tempfile::tempdir().unwrap();
            let foreign_log = steps_log(foreign.path(), 0..=1);
            Connection::open(&foreign_log)
                .unwrap()
                .execute(
                    "INSERT INTO steps VALUES (2, ?1, NULL, x'00')",
                    [ERROR_STEP_TYPE],
                )
                .unwrap();
            let conversations = fresh.path().join("conversations");
            std::fs::remove_dir(&conversations).unwrap();
            std::os::unix::fs::symlink(foreign_log.parent().unwrap(), &conversations).unwrap();
            assert_eq!(read_prompt_step(&baseline, None), None);
        }
    }
}

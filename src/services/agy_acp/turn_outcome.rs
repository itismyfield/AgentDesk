// Ported from pingdotgg/t3code (MIT): apps/server/src/provider/acp/AntigravityTurnOutcome.ts

//! agy reports an upstream API failure as a chat message and `end_turn`; its session log ends
//! that turn with an error step, read here only from the steps the current prompt added.

use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension};

use super::session_files::{managed_path, open_read_only};

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::Value;

/// CORTEX_STEP_TYPE_ERROR_MESSAGE in the native trajectory.
pub const ERROR_STEP_TYPE: i64 = 17;
/// CORTEX_STEP_TYPE_PLANNER_RESPONSE: the model answered within this turn.
pub const PLANNER_RESPONSE_STEP_TYPE: i64 = 15;
/// CORTEX_STEP_STATUS_DONE.
pub const DONE_STEP_STATUS: i64 = 3;
/// The harness error text leads the payload; a Go stack trace follows it.
pub const MAX_ERROR_PAYLOAD_BYTES: usize = 16_384;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static pattern")
}

const DURATION: &str = r"((?:\d+(?:\.\d+)?(?:ns|us|µs|μs|ms|h|m|s))+)";
// Antigravity 1.5 with a Google account writes "STATUS (code NNN): message".
static STATUS_ERROR: LazyLock<Regex> =
    LazyLock::new(|| re(r"([A-Z_]+) \(code (\d{3})\): (\P{Cc}+)"));
static API_ERROR_START: LazyLock<Regex> = LazyLock::new(|| re(r"Error (\d{3}), Message: "));
static API_STATUS: LazyLock<Regex> = LazyLock::new(|| re(r"^(?:[A-Z_]+|\d{3}[^,\n]*)"));
// Details arrive as a Go map (`reason:QUOTA_EXHAUSTED`) or as the HTTP JSON body.
static QUOTA_EXHAUSTED: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\breason"?\s*:\s*"?QUOTA_EXHAUSTED\b"#));
// Claude rejects a saved thinking block without a valid signature; every later prompt fails too.
static INVALID_THINKING_SIGNATURE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\bmessages\.\d+\.content\.\d+(?:\.thinking\.signature: Field required|: Invalid `signature` in `thinking` block)",
    )
});
static RESET_TIMESTAMP: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\bquotaResetTimeStamp"?\s*:\s*"?([^\s\]",}]+)"#));
static RESET_DELAY: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r#"\bquotaResetDelay"?\s*:\s*"?{DURATION}[\s\]",}}]"#
    ))
});
// google.rpc.RetryInfo, which plain rate limits carry instead of a quota reset.
static RETRY_DELAY: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r#"\bretryDelay"?\s*:\s*"?{DURATION}[\s\]",}}]"#)));
// Antigravity 1.5 may state the reset only in the message: "... Resets in 4m42s.".
static RESETS_IN: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"\bResets in {DURATION}")));
static DURATION_PART: LazyLock<Regex> =
    LazyLock::new(|| re(r"(\d+(?:\.\d+)?)(ns|us|µs|μs|ms|h|m|s)"));

/// The last step the current prompt added to the session log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LastStep {
    pub step_type: i64,
    pub status: Option<i64>,
    pub payload: Vec<u8>,
    /// A planner response appeared anywhere in this turn.
    pub reached_model: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureClass {
    UsageLimit,
    ProviderError,
    PermissionError,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Reusable,
    /// The native history itself is unsendable; the next message needs a fresh session.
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
    /// A prompt that resumes the turn, for a transient edge error after the model answered.
    pub resume_with: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The reply finished although `session/prompt` never answered.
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
}

/// `(http status, message, status name)` from the Go harness's rendering of a Google API error.
fn api_error(text: &str) -> Option<(String, String, String)> {
    for start in API_ERROR_START.captures_iter(text) {
        let whole = start.get(0)?;
        let rest = &text[whole.end()..];
        // A message stops at the next error, so each start scans its own span.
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

/// The JSON object starting at `start`, if its braces balance.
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

/// `Some(validation_url)` when the body asks the Google account to verify itself.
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

pub(super) fn prompt_failure(
    baseline: Option<&PromptBaseline>,
    result: Result<&super::wire::StopReason, &str>,
) -> Option<TurnFailure> {
    let step = baseline.and_then(|before| read_prompt_step(before, None));
    match result {
        Ok(stop) if stop.completed() => turn_failure("end_turn", step.as_ref(), None),
        Ok(_) => None,
        Err(message) => media_failure(message, step.is_some_and(|step| step.reached_model)),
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

/// `None` is a successful turn as far as the stop reason and log can tell.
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
    // The agent maps only the SDK's QUOTA_EXHAUSTED stop reason to `refusal`.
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
    let Some((http, message, status)) = api else {
        return Some(TurnFailure::new(
            FailureClass::ProviderError,
            "Antigravity stopped this turn because of an error.",
        ));
    };
    let rate_limited = http == "429" || status == "RESOURCE_EXHAUSTED";
    // A 404 before the model answered is an unknown or unentitled model; after, a transient edge error.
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

/// A retired prompt is checked long after its error, so a relative reset delay has no anchor.
pub fn prompt_outcome(
    stop_reason: &str,
    step: Option<&LastStep>,
    now: Option<DateTime<Utc>>,
    retired: bool,
) -> Option<Outcome> {
    let failure = turn_failure(stop_reason, step, if retired { None } else { now });
    let finished = retired
        && failure.is_none()
        && step.is_some_and(|step| {
            step.step_type == PLANNER_RESPONSE_STEP_TYPE && step.status == Some(DONE_STEP_STATUS)
        });
    if finished {
        return Some(Outcome::Completed);
    }
    failure.map(Outcome::Failed)
}

/// Where the current prompt's steps start in this session's own log, read before the prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptBaseline {
    path: PathBuf,
    session: String,
    /// `(dev, ino)` of the log before the prompt; `None` when the prompt will create it.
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

/// `Ok(None)` when the database has no `steps` table yet.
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

/// The final step after `index` is the current prompt's own; whether the model answered spans
/// the whole turn from `turn_start`.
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

/// `None` leaves only the typed stop reason: the log is unreadable, or is a link or other entry
/// that is not this session's own file.
pub fn prompt_baseline(profile: &Path, session: &str) -> Option<PromptBaseline> {
    let native = !session.is_empty()
        && session
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !native || !std::fs::symlink_metadata(profile).ok()?.is_dir() {
        return None;
    }
    let (conversations, _) = managed_path(profile, &["antigravity-acp", "conversations"], false)?;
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

/// The last step this prompt added, from the same file as before the prompt or one it created.
/// `turn_start` is the first prompt's baseline when a prompt-steer continues the turn.
pub fn read_prompt_step(
    baseline: &PromptBaseline,
    turn_start: Option<&PromptBaseline>,
) -> Option<LastStep> {
    // The whole managed path is proved again: a linked `conversations` is not this session's log.
    let (profile, name) = (
        baseline.path.ancestors().nth(3)?,
        baseline.path.file_name()?.to_str()?,
    );
    if !std::fs::symlink_metadata(profile).ok()?.is_dir() {
        return None;
    }
    let (_, meta) = managed_path(profile, &["antigravity-acp", "conversations", name], true)?;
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

    fn error_step(text: &str, reached_model: bool) -> LastStep {
        LastStep {
            step_type: ERROR_STEP_TYPE,
            status: None,
            payload: text.as_bytes().to_vec(),
            reached_model,
        }
    }

    fn now() -> Option<DateTime<Utc>> {
        Some(
            DateTime::parse_from_rfc3339("2026-12-08T00:00:00Z")
                .unwrap()
                .to_utc(),
        )
    }

    #[test]
    fn stop_reason_and_error_step_classify_the_turn() {
        assert_eq!(turn_failure("end_turn", None, now()), None);
        assert_eq!(turn_failure("cancelled", None, now()), None);
        let quota = turn_failure("refusal", None, now()).unwrap();
        assert_eq!(quota.class, FailureClass::UsageLimit);
        assert_eq!(
            (quota.code.as_deref(), quota.retryable),
            (Some("QUOTA_EXHAUSTED"), true)
        );

        let rate = error_step(
            r#"Error 429, Message: Resource has been exhausted, Status: RESOURCE_EXHAUSTED {"retryDelay": "1m30s"}"#,
            false,
        );
        let failure = turn_failure("end_turn", Some(&rate), now()).unwrap();
        assert_eq!(failure.class, FailureClass::UsageLimit);
        assert_eq!(failure.message, "Resource has been exhausted");
        assert_eq!(
            failure.reset_at.as_deref(),
            Some("2026-12-08T00:01:30.000Z")
        );

        let gone = "NOT_FOUND (code 404): Requested entity was not found.";
        let unentitled = turn_failure("end_turn", Some(&error_step(gone, false)), now()).unwrap();
        assert_eq!(
            (unentitled.retryable, unentitled.resume_with),
            (false, None)
        );
        let transient = turn_failure("end_turn", Some(&error_step(gone, true)), now()).unwrap();
        assert_eq!(
            (transient.retryable, transient.resume_with),
            (true, Some("continue"))
        );
        assert_eq!(transient.code.as_deref(), Some("NOT_FOUND"));

        let quota_text = error_step(
            "upstream: reason:QUOTA_EXHAUSTED ... Resets in 4m42s.",
            false,
        );
        let quota = turn_failure("end_turn", Some(&quota_text), now()).unwrap();
        assert_eq!(quota.reset_at.as_deref(), Some("2026-12-08T00:04:42.000Z"));

        let signature = error_step(
            "messages.3.content.0: Invalid `signature` in `thinking` block",
            true,
        );
        let broken = turn_failure("end_turn", Some(&signature), now()).unwrap();
        assert_eq!(broken.disposition, Disposition::Broken);

        let verify = error_step(
            r#"HTTP 403 {"error": {"code": 403, "status": "PERMISSION_DENIED", "details": [{"@type":
            "type.googleapis.com/google.rpc.ErrorInfo", "domain": "cloudcode-pa.googleapis.com",
            "reason": "VALIDATION_REQUIRED", "metadata": {"validation_url": "https://v/x"}}]}} trace"#,
            false,
        );
        let verify = turn_failure("end_turn", Some(&verify), now()).unwrap();
        assert_eq!(verify.class, FailureClass::PermissionError);
        assert_eq!(verify.verification_url.as_deref(), Some("https://v/x"));

        let opaque = turn_failure("end_turn", Some(&error_step("panic: x", true)), now()).unwrap();
        assert_eq!(opaque.class, FailureClass::ProviderError);
        assert!(!opaque.retryable);
    }

    fn steps_log(profile: &Path, rows: std::ops::RangeInclusive<i64>) -> PathBuf {
        let dir = profile.join("antigravity-acp").join("conversations");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s-1.db");
        let db = Connection::open(&path).unwrap();
        db.execute(
            "CREATE TABLE IF NOT EXISTS steps (idx INTEGER, step_type INTEGER, status INTEGER, step_payload BLOB)",
            [],
        )
        .unwrap();
        for idx in rows {
            let row = (
                idx,
                PLANNER_RESPONSE_STEP_TYPE,
                DONE_STEP_STATUS,
                b"ok".to_vec(),
            );
            db.execute("INSERT INTO steps VALUES (?1, ?2, ?3, ?4)", row)
                .unwrap();
        }
        path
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
        // A steer's baseline still sees the planner reply the turn's first prompt got.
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
            // A log replaced after the baseline is not this prompt's; only unix has its inode.
            let elsewhere = tempfile::tempdir_in(profile.path()).unwrap();
            std::fs::rename(steps_log(elsewhere.path(), 0..=11), &path).unwrap();
            assert_eq!(read_prompt_step(&baseline, None), None);

            // No log at the start, then `conversations` swapped for a link to another profile's log.
            let fresh = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(fresh.path().join("antigravity-acp/conversations")).unwrap();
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
            let conversations = fresh.path().join("antigravity-acp/conversations");
            std::fs::remove_dir(&conversations).unwrap();
            std::os::unix::fs::symlink(foreign_log.parent().unwrap(), &conversations).unwrap();
            assert_eq!(read_prompt_step(&baseline, None), None);
        }
    }

    #[test]
    fn retired_prompt_with_finished_reply_completes() {
        let done = LastStep {
            step_type: PLANNER_RESPONSE_STEP_TYPE,
            status: Some(DONE_STEP_STATUS),
            payload: Vec::new(),
            reached_model: true,
        };
        assert_eq!(
            prompt_outcome("end_turn", Some(&done), now(), true),
            Some(Outcome::Completed)
        );
        assert_eq!(prompt_outcome("end_turn", Some(&done), now(), false), None);
        let rate = error_step(
            "Error 503, Message: busy, Status: UNAVAILABLE retryDelay: 5s ",
            false,
        );
        let Some(Outcome::Failed(retired)) = prompt_outcome("end_turn", Some(&rate), now(), true)
        else {
            panic!("a retired error step still fails");
        };
        // A retired check has no anchor for a relative delay.
        assert_eq!((retired.retryable, retired.reset_at), (true, None));
    }
}

#[cfg(all(test, unix))]
mod resident_budget_tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    use crate::services::agent_protocol::StreamMessage;
    use crate::services::agy_acp::{Launch, actor, turn};
    use crate::services::tui_o::store::agy_spool::{
        AgyReservation, AgySpool, AgyTarget,
        replay::{AgyOutcome, replay},
    };
    use crate::test_support::wait::{WAIT_CAP, join_within};

    const AGENT: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, sqlite3, sys

def send(**fields):
    print(json.dumps(dict(jsonrpc='2.0', **fields)), flush=True)

def options(model):
    return [dict(id='model', type='select', currentValue=model, options=[dict(value='flash')])]

root = pathlib.Path.home() / '.gemini/antigravity-acp/conversations'
root.mkdir(parents=True, exist_ok=True)
generation = 0
for line in sys.stdin:
    request = json.loads(line)
    method = request['method']
    params = request['params']
    if method == 'initialize':
        result = dict(protocolVersion=1, agentCapabilities={})
    elif method == 'session/new':
        generation += 1
        assert generation <= 2
        session = '7c9e6679-7425-40de-944b-e07fc1f90ae' + str(generation)
        db = sqlite3.connect(root / (session + '.db'))
        db.execute('CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)')
        selected = False
        prompted = False
        result = dict(sessionId=session, configOptions=options('default'))
    elif method == 'session/set_config_option':
        assert params['sessionId'] == session and params['value'] == 'flash'
        selected = True
        result = dict(configOptions=options('flash'))
    else:
        assert selected and method == 'session/prompt' and params['sessionId'] == session
        text = params['prompt'][0]['text']
        assert ('system-marker' in text) == (not prompted)
        prompted = True
        if 'second' in text:
            with open('attempts', 'a') as f:
                print(session, file=f)
        if 'second' in text and (generation == 1 or os.environ['MODE'] == 'repeat'):
            if os.environ['MODE'] == 'reached':
                with db:
                    db.execute('INSERT INTO steps VALUES (0, 15, ?)', (b'planner',))
            if os.environ['MODE'] == 'usage':
                send(method='session/update', params=dict(sessionId=session, update=dict(
                    sessionUpdate='usage_update', used=1, size=2)))
            if os.environ['MODE'] == 'tool':
                send(method='session/update', params=dict(sessionId=session, update=dict(
                    sessionUpdate='tool_call_update', toolCallId='exec', kind='execute', status='in_progress')))
            if os.environ['MODE'] in ('rpc', 'repeat', 'reached', 'tool', 'usage'):
                send(id=request['id'], error=dict(code=-32000, message='request inline media budget exceeded'))
                continue
            with db:
                db.execute('INSERT INTO steps VALUES (0, 17, ?)', (b'exceeds remaining inline media budget',))
        else:
            assert ('second' if generation == 2 else 'first') in text
            send(method='session/update', params=dict(sessionId=session, update=dict(
                sessionUpdate='agent_message_chunk', content=dict(type='text', text='answer'))))
        result = dict(stopReason='end_turn')
    send(id=request['id'], result=result)
"#;

    fn recover(mode: &'static str) {
        join_within(
            std::thread::spawn(move || {
                let dir = tempfile::tempdir().unwrap();
                let root = dir.path();
                let program = root.join("agy");
                std::fs::write(&program, AGENT).unwrap();
                std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
                let handle = actor::spawn(None, Duration::from_millis(300));
                for (id, text) in [(1, "first"), (2, "second")] {
                    let launch = Launch {
                        program: program.clone(),
                        resolution: None,
                        args: super::super::ACP_ARGS.map(str::to_owned).to_vec(),
                        cwd: root.into(),
                        env: vec![
                            ("HOME".into(), root.to_str().unwrap().into()),
                            ("MODE".into(), mode.into()),
                        ],
                        unset_env: vec!["GEMINI_HOME".into(), "GEMINI_CLI_HOME".into()],
                    };
                    let mut spool = AgySpool::reserve(
                        root,
                        AgyReservation {
                            destination: 41,
                            logical_channel: 41,
                            message: id,
                            nonce: uuid::Uuid::new_v4(),
                            session_key: "discord:41",
                            writer_generation: std::num::NonZeroU64::MIN,
                            resume: None,
                        },
                    )
                    .unwrap();
                    let (sender, stream) = channel();
                    let request = actor::TurnRequest {
                        turn: id,
                        launch,
                        text: text.into(),
                        model: Some("flash".into()),
                        system: Some("system-marker".into()),
                        uuid_session: true,
                        events: channel().0,
                    };
                    turn::drive(
                        &handle,
                        request,
                        turn::Outputs {
                            sender,
                            spool: Some(&mut spool),
                            shared_session: None,
                            cancel: None,
                            conversation: None,
                        },
                    )
                    .unwrap();
                    let messages = stream.try_iter().collect::<Vec<_>>();
                    if id == 2 && matches!(mode, "repeat" | "reached" | "tool" | "usage") {
                        assert!(
                            matches!(messages.as_slice(), [StreamMessage::Error { .. }]),
                            "{messages:?}"
                        );
                        let attempts = std::fs::read_to_string(root.join("attempts")).unwrap();
                        if mode != "repeat" {
                            assert_eq!(attempts.lines().count(), 1);
                            continue;
                        }
                        assert_eq!(
                            attempts.lines().collect::<Vec<_>>(),
                            [
                                "7c9e6679-7425-40de-944b-e07fc1f90ae1",
                                "7c9e6679-7425-40de-944b-e07fc1f90ae2"
                            ]
                        );
                        continue;
                    }
                    assert!(
                        matches!(messages.as_slice(),
                    [StreamMessage::Text { content }, StreamMessage::Done { result, .. }]
                    if content == "answer" && result == content),
                        "{mode} {id}: {messages:?}"
                    );
                    let target = AgyTarget {
                        destination: 41,
                        logical_channel: 41,
                    };
                    let recorded = replay(root, target, id, None).unwrap();
                    let AgyOutcome::Sealed(seal) = recorded.outcome else {
                        panic!("{recorded:?}")
                    };
                    assert_eq!(
                        seal.conversation_id.to_string(),
                        format!("7c9e6679-7425-40de-944b-e07fc1f90ae{id}")
                    );
                    assert_eq!(seal.body, "answer");
                }
            }),
            WAIT_CAP,
        );
    }

    #[test]
    fn inline_media_resident_exhaustion_delivers_one_error() {
        recover("repeat");
        recover("reached");
        recover("tool");
        recover("usage");
    }

    #[test]
    fn inline_media_trajectory_recovers_resident_and_seals_one_conversation() {
        recover("trajectory");
    }

    #[test]
    fn inline_media_rpc_recovers_resident_and_seals_one_conversation() {
        recover("rpc");
    }
}

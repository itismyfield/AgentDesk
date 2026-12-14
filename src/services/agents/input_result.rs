//! Which execution consumed an accepted input and how it ended, read only from owner records: its
//! queue file, its inflight row, then its `turns` receipt. A delivery response is never evidence.

use serde_json::{Value, json};
use sqlx::PgPool;

use super::delegation::DelegationOrigin;
pub use super::origin_metadata::{MAX_ORIGIN_ID_LEN, metadata_origin_id, metadata_receipt_origins};
use super::origin_metadata::{ORIGIN_PREFIX, REFERENCE_FIELD, raw_metadata_origin};
use crate::db::turns::{OriginReceipt, TerminalOutcome, find_origin_receipt};

/// Checks a caller-supplied origin without changing its spelling.
pub fn validate_public_origin(origin_id: Option<&str>) -> Result<(), &'static str> {
    if origin_id.is_some_and(|origin| origin.trim().starts_with(ORIGIN_PREFIX)) {
        return Err("origin_id_reserved");
    }
    Ok(())
}

/// Validates origins supplied in a public start or plain handoff, then places the body origin.
pub fn start_metadata_with_origin(
    mut metadata: Option<Value>,
    origin_id: Option<&str>,
) -> Result<Option<Value>, &'static str> {
    validate_public_origin(origin_id)?;
    validate_public_origin(raw_metadata_origin(metadata.as_ref()))?;
    clear_receipt_reference(&mut metadata);
    place_start_origin(metadata, origin_id)
}

/// Carries a server-minted delegation through the same metadata conflict check.
pub(super) fn start_metadata_with_delegation(
    mut metadata: Option<Value>,
    origin: &DelegationOrigin,
) -> Result<Option<Value>, &'static str> {
    clear_receipt_reference(&mut metadata);
    place_start_origin(metadata, Some(&origin.id()))
}

fn clear_receipt_reference(metadata: &mut Option<Value>) {
    if let Some(fields) = metadata.as_mut().and_then(Value::as_object_mut) {
        fields.remove(REFERENCE_FIELD);
    }
}

fn place_start_origin(
    metadata: Option<Value>,
    origin_id: Option<&str>,
) -> Result<Option<Value>, &'static str> {
    let Some(origin) = origin_id.map(str::trim).filter(|origin| !origin.is_empty()) else {
        return Ok(metadata);
    };
    if origin.len() > MAX_ORIGIN_ID_LEN {
        return Err("origin_id_too_long");
    }
    let mut metadata = metadata.unwrap_or_else(|| serde_json::json!({}));
    let Some(fields) = metadata.as_object_mut() else {
        return Err("metadata_not_object");
    };
    let human = fields
        .entry("human_input")
        .or_insert_with(|| serde_json::json!({}));
    let Some(human) = human.as_object_mut() else {
        return Err("metadata_not_object");
    };
    match human.get("origin_id").and_then(Value::as_str) {
        Some(existing) if existing.trim() != origin => return Err("origin_id_conflict"),
        _ => {}
    }
    human.insert("origin_id".into(), Value::String(origin.to_string()));
    Ok(Some(metadata))
}

/// One channel of the agent and the provider whose inflight row would run there.
pub struct OriginChannel {
    pub provider: String,
    pub channel_id: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputResult {
    /// An inflight row names the origin; no terminal is committed yet.
    Running {
        channel_id: u64,
        execution_id: String,
    },
    Terminal(OriginReceipt),
    /// Admitted and still waiting in the channel's owner queue; no execution has taken it.
    Accepted {
        channel_id: u64,
    },
}

/// Reads queue files, inflight rows, then receipts, each writer committing the next before removing
/// the last; any terminal outranks a running row, which outranks a waiting one.
pub async fn lookup(
    pool: &PgPool,
    agent_id: &str,
    origin_id: &str,
    channels: &[OriginChannel],
) -> Result<Option<InputResult>, String> {
    let waiting = queued(origin_id, channels);
    let mut running = None;
    for channel in channels {
        if running.is_none() {
            running = running_execution(channel, origin_id)?;
        }
    }
    let channel_ids: Vec<String> = channels
        .iter()
        .map(|channel| channel.channel_id.to_string())
        .collect();
    let marked = matches!(running, Some(InputResult::Terminal(_)));
    let owed = matches!(waiting, Ok(Some(InputResult::Terminal(_))));
    match find_origin_receipt(pool, origin_id, agent_id, &channel_ids).await {
        Ok(Some(receipt)) => Ok(Some(InputResult::Terminal(receipt))),
        // A terminal not yet in the database: a marked row's, then a removal still owed.
        _ if marked => Ok(running),
        _ if owed => waiting,
        Ok(None) if running.is_some() => Ok(running),
        Ok(None) => waiting,
        Err(error) => Err(error.to_string()),
    }
}

/// An origin still in an owner queue file reads accepted; one removed unrun reads its owed receipt.
fn queued(origin_id: &str, channels: &[OriginChannel]) -> Result<Option<InputResult>, String> {
    use crate::services::turn_orchestrator::{Waiting, waiting_origin};
    for channel in channels {
        let id = channel.channel_id;
        match waiting_origin(&channel.provider, id, origin_id)? {
            Some(Waiting::Accepted) => return Ok(Some(InputResult::Accepted { channel_id: id })),
            Some(Waiting::Owed(owed)) => {
                let at = chrono::DateTime::from_timestamp_millis(owed.at_ms as i64)
                    .ok_or("owed receipt instant out of range")?;
                return Ok(Some(InputResult::Terminal(OriginReceipt {
                    turn_id: format!("discord:{id}:{}", owed.message_id),
                    channel_id: id.to_string(),
                    terminal_outcome: owed.outcome.as_str().to_string(),
                    terminal_confirmed_at: at,
                })));
            }
            None => {}
        }
    }
    Ok(None)
}

pub(super) fn running_delegation(
    channel: &OriginChannel,
    origin: &str,
    reference: &str,
    message: u64,
) -> Result<Option<InputResult>, String> {
    running(channel, origin, Some((reference, message)))
}

fn running_execution(channel: &OriginChannel, origin: &str) -> Result<Option<InputResult>, String> {
    running(channel, origin, None)
}

fn running(
    channel: &OriginChannel,
    origin_id: &str,
    expected: Option<(&str, u64)>,
) -> Result<Option<InputResult>, String> {
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    let path = root
        .join("runtime")
        .join("discord_inflight")
        .join(&channel.provider)
        .join(format!("{}.json", channel.channel_id));
    let data = match std::fs::read_to_string(&path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("inflight row unreadable: {error}")),
    };
    let row: Value =
        serde_json::from_str(&data).map_err(|error| format!("inflight row unparsable: {error}"))?;
    let names_origin = row
        .get("input_origin_ids")
        .and_then(Value::as_array)
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(origin_id)));
    let message = row.get("user_msg_id").and_then(Value::as_u64).unwrap_or(0);
    if expected.is_some_and(|(reference, expected_message)| {
        message != expected_message
            || row["channel_id"].as_u64() != Some(channel.channel_id)
            || row["logical_channel_id"]
                .as_u64()
                .unwrap_or(channel.channel_id)
                != channel.channel_id
            || row["provider"].as_str() != Some(channel.provider.as_str())
            || !row["input_origin_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(reference)))
    }) {
        return Ok(None);
    }
    if !names_origin || message == 0 {
        return Ok(None);
    }
    let execution_id = format!("discord:{}:{message}", channel.channel_id);
    let marked = row.get("terminal_receipt").and_then(|mark| {
        let outcome = mark.get("outcome")?.as_str()?;
        let confirmed_at = mark.get("confirmed_at")?.as_str()?;
        Some((outcome.to_string(), confirmed_at.parse().ok()?))
    });
    Ok(Some(match marked {
        Some((terminal_outcome, terminal_confirmed_at)) => InputResult::Terminal(OriginReceipt {
            turn_id: execution_id,
            channel_id: channel.channel_id.to_string(),
            terminal_outcome,
            terminal_confirmed_at,
        }),
        None => InputResult::Running {
            channel_id: channel.channel_id,
            execution_id,
        },
    }))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerState {
    Verified,
    Pending,
    Unavailable,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerStatus {
    Success,
    Partial,
    Failed,
    Cancelled,
    Blocked,
    Unreported,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum VerificationOutcome {
    Passed,
    Failed,
    NotRun,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    kind: String,
    #[serde(rename = "ref")]
    reference: String,
    label: String,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Verification {
    label: String,
    outcome: VerificationOutcome,
    #[serde(rename = "ref")]
    reference: Option<String>,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct HumanAction {
    one_action: String,
    tried: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerResult {
    version: u8,
    status: WorkerStatus,
    summary: Option<String>,
    artifacts: Vec<Artifact>,
    verification: Vec<Verification>,
    unresolved: Vec<String>,
    human_action: Option<HumanAction>,
}

impl WorkerResult {
    pub fn status(&self) -> &WorkerStatus {
        &self.status
    }

    pub fn summary(&self) -> Option<&str> {
        self.summary.as_deref()
    }

    fn with_status(status: WorkerStatus) -> Self {
        Self {
            version: 1,
            status,
            summary: None,
            artifacts: Vec::new(),
            verification: Vec::new(),
            unresolved: Vec::new(),
            human_action: None,
        }
    }

    fn validated(self) -> Option<Self> {
        let result = self;
        let label = |value: &str| bounded_text(value, 240);
        let reference =
            |value: &str| bounded_text(value, 512) && !value.chars().any(char::is_control);
        (result.version == 1
            && result
                .summary
                .as_deref()
                .is_none_or(|text| bounded_text(text, 2000))
            && result.artifacts.len() <= 12
            && result
                .artifacts
                .iter()
                .all(|a| label(&a.kind) && label(&a.label) && reference(&a.reference))
            && result.verification.len() <= 12
            && result
                .verification
                .iter()
                .all(|v| label(&v.label) && v.reference.as_deref().is_none_or(reference))
            && result.unresolved.len() <= 12
            && result.unresolved.iter().all(|item| bounded_text(item, 512))
            && result.human_action.as_ref().is_none_or(|action| {
                bounded_text(&action.one_action, 512)
                    && action.tried.len() <= 12
                    && action.tried.iter().all(|item| bounded_text(item, 512))
            }))
        .then_some(result)
    }
}

fn bounded_text(text: &str, bytes: usize) -> bool {
    !text.trim().is_empty() && text.len() <= bytes && !text.contains('\0')
}

#[derive(Debug, PartialEq, Eq)]
pub struct WorkerResultProjection {
    pub answer: Option<FinalAnswer>,
    pub answer_state: AnswerState,
    pub worker_result: WorkerResult,
}

impl WorkerResultProjection {
    fn without_answer(answer_state: AnswerState, status: WorkerStatus) -> Self {
        Self {
            answer: None,
            answer_state,
            worker_result: WorkerResult::with_status(status),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct FinalAnswer {
    pub text: String,
    pub boundary: Value,
    pub source: &'static str,
}

pub async fn project_worker_result(
    pool: &PgPool,
    receipt: &OriginReceipt,
) -> Result<WorkerResultProjection, String> {
    use {AnswerState::Unavailable, WorkerStatus::Unreported};
    let status = match receipt.terminal_outcome.as_str() {
        "cancelled" => Some(WorkerStatus::Cancelled),
        "failed" => Some(WorkerStatus::Failed),
        outcome if outcome != TerminalOutcome::Completed.as_str() => Some(Unreported),
        _ => None,
    };
    if let Some(status) = status {
        return Ok(WorkerResultProjection::without_answer(Unavailable, status));
    }

    let projection =
        crate::db::session_transcripts::load_terminal_transcript_evidence(pool, receipt)
            .await
            .map_err(|error| format!("read final answer record failed: {error}"))?;
    match projection {
        crate::db::session_transcripts::TerminalTranscriptEvidence::Uncommitted => Ok(
            WorkerResultProjection::without_answer(AnswerState::Pending, Unreported),
        ),
        crate::db::session_transcripts::TerminalTranscriptEvidence::Unavailable => Ok(
            WorkerResultProjection::without_answer(Unavailable, Unreported),
        ),
        crate::db::session_transcripts::TerminalTranscriptEvidence::Antigravity(events) => {
            let mut candidates = events
                .iter()
                .map(|record| project_terminal_event(&receipt.turn_id, record));
            let first = candidates.next().flatten();
            let matching =
                first.filter(|first| candidates.all(|candidate| candidate.as_ref() == Some(first)));
            Ok(matching
                .unwrap_or_else(|| WorkerResultProjection::without_answer(Unavailable, Unreported)))
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TerminalEnvelope {
    final_answer_text: Value,
    worker_result_v1: WorkerResult,
}

fn project_terminal_event(turn_id: &str, events: &Value) -> Option<WorkerResultProjection> {
    let mut results = events
        .as_array()?
        .iter()
        .enumerate()
        .filter(|(_, event)| event.get("kind").and_then(Value::as_str) == Some("result"));
    let (index, event) = results.next()?;
    if results.next().is_some() || event.get("is_error").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let index = event
        .get("result_event_index")
        .map_or_else(|| u64::try_from(index).ok(), Value::as_u64)?;
    let content = event.get("content").and_then(Value::as_str);
    let status = event.get("status").and_then(Value::as_str);
    if status.is_some_and(|status| !matches!(status, "success" | "partial" | "no_reply")) {
        return None;
    }
    let declared = event.get("worker_result_v1").and_then(|value| {
        let result: WorkerResult = serde::Deserialize::deserialize(value).ok()?;
        result.validated()
    });
    let envelope = content
        .filter(|text| text.len() <= 128 * 1024)
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .filter(|value| {
            value.get("worker_result_v1").is_some() || value.get("final_answer_text").is_some()
        });
    let envelope = match envelope {
        Some(value) => {
            let envelope: TerminalEnvelope = serde_json::from_value(value).ok()?;
            let result = envelope.worker_result_v1.validated()?;
            let answer = match envelope.final_answer_text {
                Value::String(answer) => Some(answer),
                Value::Null => None,
                _ => return None,
            };
            Some((result, answer))
        }
        None => None,
    };
    let (worker_result, text) = match (declared, envelope) {
        (Some(declared), None) => (declared, content.map(str::to_string)),
        (None, Some((result, text))) => (result, text),
        (Some(_), Some(_)) => return None,
        (None, None) => (
            WorkerResult::with_status(if status == Some("partial") {
                WorkerStatus::Partial
            } else {
                WorkerStatus::Unreported
            }),
            content.map(str::to_string),
        ),
    };
    let answer = text
        .filter(|text| {
            !text.trim().is_empty()
                && text.trim() != "NO_REPLY"
                && status != Some(crate::db::session_transcripts::NO_REPLY_RESULT_STATUS)
        })
        .map(|text| FinalAnswer {
            text,
            boundary: json!({"turn_id": turn_id, "result_event_index": index}),
            source: "agy_terminal_result",
        });
    Some(WorkerResultProjection {
        answer_state: if answer.is_some() {
            AnswerState::Verified
        } else {
            AnswerState::Unavailable
        },
        answer,
        worker_result,
    })
}

#[cfg(test)]
#[path = "input_result_tests.rs"]
mod tests;

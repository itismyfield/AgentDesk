//! Which execution consumed an accepted input and how it ended, read only from owner records: its
//! queue file, its inflight row, then its `turns` receipt. A delivery response is never evidence.

use serde_json::{Value, json};
use sqlx::PgPool;

use super::delegation::DelegationOrigin;
pub use super::origin_metadata::{MAX_ORIGIN_ID_LEN, metadata_origin_id, metadata_receipt_origins};
use super::origin_metadata::{ORIGIN_PREFIX, REFERENCE_FIELD, raw_metadata_origin};
use crate::db::agents::AgentChannelBindings;
pub use crate::db::session_transcripts::AnswerAbsenceReason;
use crate::db::session_transcripts::headless_final_message;
use crate::db::turns::{OriginReceipt, TerminalOutcome, find_agent_input_receipt};
use crate::services::provider::ProviderKind;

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
    let mut metadata = metadata.unwrap_or_else(|| json!({}));
    let Some(fields) = metadata.as_object_mut() else {
        return Err("metadata_not_object");
    };
    let human = fields.entry("human_input").or_insert_with(|| json!({}));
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

pub(super) fn resolve_channel(channel: &str) -> Option<u64> {
    crate::config::resolve_channel_alias(channel)
        .or_else(|| channel.trim().parse().ok())
        .filter(|id| *id > 0)
}

#[derive(Debug, Clone, Copy)]
pub struct DelegatedChannel {
    pub id: u64,
    pub own_thread: bool,
}

pub fn origin_channels(
    bindings: &AgentChannelBindings,
    delegated: Option<DelegatedChannel>,
) -> Vec<OriginChannel> {
    let mut ids = Vec::new();
    let bound = match delegated {
        Some(worker) if worker.own_thread => Vec::new(),
        _ => bindings.all_channels(),
    };
    let bound = bound.iter().filter_map(|c| resolve_channel(c));
    for id in bound.chain(delegated.map(|worker| worker.id)) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let unnamed = [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ];
    ids.into_iter()
        .flat_map(|channel_id| {
            let named = bindings.provider_for_channel(|c| resolve_channel(c) == Some(channel_id));
            let providers = named.map_or_else(|| unnamed.to_vec(), |provider| vec![provider]);
            providers.into_iter().map(move |provider| OriginChannel {
                provider: provider.as_str().to_string(),
                channel_id,
            })
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputResult {
    /// An inflight row names the origin; no terminal is committed yet.
    Running {
        channel_id: u64,
        execution_id: String,
    },
    Terminal(OriginReceipt),
    Retained(OriginReceipt),
    /// Admitted and still waiting in the channel's owner queue; no execution has taken it.
    Accepted {
        channel_id: u64,
    },
}

impl From<OriginReceipt> for InputResult {
    fn from(receipt: OriginReceipt) -> Self {
        match receipt.retained_reason {
            Some(_) => Self::Retained(receipt),
            None => Self::Terminal(receipt),
        }
    }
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
    let owed = matches!(
        waiting,
        Ok(Some(InputResult::Terminal(_) | InputResult::Retained(_)))
    );
    match find_agent_input_receipt(pool, origin_id, agent_id, &channel_ids).await {
        Ok(Some(receipt)) => Ok(Some(receipt.into())),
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
                let receipt = OriginReceipt {
                    provider: Some(channel.provider.clone()),
                    turn_id: format!("discord:{id}:{}", owed.message_id),
                    channel_id: id.to_string(),
                    terminal_outcome: owed.outcome.as_str().to_string(),
                    terminal_confirmed_at: at,
                    retained_reason: owed.retained_reason,
                };
                return Ok(Some(receipt.into()));
            }
            None => {}
        }
    }
    Ok(None)
}

fn running_execution(
    channel: &OriginChannel,
    origin_id: &str,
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
            provider: Some(channel.provider.clone()),
            turn_id: execution_id,
            channel_id: channel.channel_id.to_string(),
            terminal_outcome,
            terminal_confirmed_at,
            retained_reason: None,
        }),
        None => InputResult::Running {
            channel_id: channel.channel_id,
            execution_id,
        },
    }))
}

#[derive(Debug, PartialEq, Eq)]
pub struct FinalAnswer {
    pub text: String,
    pub boundary: Value,
    pub source: &'static str,
}

pub struct TerminalDetails {
    pub answer: Option<FinalAnswer>,
    pub answer_absence: Option<AnswerAbsenceReason>,
    pub status: &'static str,
    pub summary: Option<String>,
    pub artifacts: Vec<Value>,
    pub unresolved_items: Vec<String>,
    pub blocked: Option<bool>,
    pub next_human_action: Option<String>,
    pub attempted_methods: Vec<String>,
}

fn final_answer_in(
    turn_id: &str,
    provider: Option<&str>,
    events: &Value,
) -> Result<FinalAnswer, AnswerAbsenceReason> {
    let provider = provider.ok_or(AnswerAbsenceReason::RecordMissing)?;
    let source = match provider {
        "antigravity" => "agy_terminal_result",
        "claude" => "claude_terminal_result",
        "codex" => "codex_terminal_message",
        _ => return Err(AnswerAbsenceReason::ResultUnverified),
    };
    let message = headless_final_message(provider, events)?;
    let mut boundary = json!({"turn_id":turn_id,"result_event_index":message.result_event_index});
    if let Some(index) = message.assistant_event_index {
        boundary["assistant_event_index"] = json!(index);
    }
    Ok(FinalAnswer {
        text: message.text.to_owned(),
        boundary,
        source,
    })
}

async fn transcript_events(
    pool: &PgPool,
    receipt: &OriginReceipt,
    agent_id: &str,
) -> Result<Result<Value, AnswerAbsenceReason>, String> {
    let Some(provider) = receipt.provider.as_deref() else {
        return Ok(Err(AnswerAbsenceReason::RecordMissing));
    };
    let destination = (receipt.turn_id.strip_prefix("discord:"))
        .and_then(|rest| rest.split(':').next())
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or(&receipt.channel_id);
    let mut rows: Vec<Option<Value>> = sqlx::query_scalar(
        "WITH live AS (
            SELECT channel_id, provider, agent_id, events_json FROM session_transcripts WHERE turn_id = $1
         ), candidates AS (
            SELECT * FROM live UNION ALL (
                SELECT channel_id, provider, agent_id, events_json FROM session_transcripts_archive
                WHERE turn_id = $1 AND NOT EXISTS (SELECT 1 FROM live) LIMIT 2
            )
         )
         SELECT CASE WHEN channel_id = $2 AND provider = $3 AND (agent_id IS NULL OR agent_id = $4)
                     THEN events_json END FROM candidates LIMIT 2",
    )
    .bind(&receipt.turn_id)
    .bind(destination)
    .bind(provider)
    .bind(agent_id)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("read final answer record failed: {error}"))?;
    Ok(match (rows.pop(), rows.is_empty()) {
        (None, _) => Err(AnswerAbsenceReason::RecordMissing),
        (Some(Some(events)), true) => Ok(events),
        _ => Err(AnswerAbsenceReason::RecordMismatch),
    })
}

fn declaration(text: &str) -> Option<Value> {
    const FIELDS: [&str; 7] = [
        "status",
        "summary",
        "artifacts",
        "unresolved_items",
        "blocked",
        "next_human_action",
        "attempted_methods",
    ];
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(|value| FIELDS.iter().any(|key| value.get(*key).is_some()))
}

fn last_declaration(events: &Value) -> Option<Value> {
    let kind = |event: &Value| event["kind"].as_str().map(str::to_owned);
    (events.as_array()?.iter().rev())
        .take_while(|event| kind(event).as_deref() != Some("user"))
        .filter(|event| matches!(kind(event).as_deref(), Some("assistant" | "result")))
        .find_map(|event| declaration(event["content"].as_str()?))
}

pub async fn terminal_details(
    pool: &PgPool,
    receipt: &OriginReceipt,
    agent_id: &str,
) -> Result<TerminalDetails, String> {
    let events = transcript_events(pool, receipt, agent_id).await?;
    let completed = receipt.terminal_outcome == TerminalOutcome::Completed.as_str();
    let answer = match &events {
        _ if !completed => Err(AnswerAbsenceReason::NotCompleted),
        Ok(events) => final_answer_in(&receipt.turn_id, receipt.provider.as_deref(), events),
        Err(reason) => Err(*reason),
    };
    let declaration = match &answer {
        Ok(answer) => declaration(&answer.text),
        Err(AnswerAbsenceReason::NotCompleted | AnswerAbsenceReason::ErrorResultEvent) => {
            events.as_ref().ok().and_then(last_declaration)
        }
        Err(_) => None,
    };
    let answer_absence = answer.as_ref().err().copied();
    let answer = answer.ok();
    let field = |key: &str| declaration.as_ref().and_then(|v| v.get(key));
    let text = |v: &Value| {
        v.as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    let items = |key: &str| (field(key).and_then(Value::as_array).into_iter()).flatten();
    let summary = match &declaration {
        Some(_) => field("summary").and_then(text),
        None => answer.as_ref().map(|a| a.text.clone()),
    };
    let artifacts = items("artifacts")
        .filter(|v| v.is_object() || v.as_str().is_some_and(|s| !s.trim().is_empty()))
        .cloned()
        .collect();
    let unresolved_items: Vec<_> = items("unresolved_items").filter_map(text).collect();
    let attempted_methods = items("attempted_methods").filter_map(text).collect();
    let declared_status = field("status").and_then(Value::as_str);
    let blocked = if declared_status == Some("blocked") {
        Some(true)
    } else {
        field("blocked").and_then(Value::as_bool)
    };
    let next_human_action = field("next_human_action").and_then(text);
    let status = match (receipt.terminal_outcome.as_str(), declared_status) {
        _ if receipt.retained_reason.is_some() => "retained",
        ("failed", _) | ("completed", Some("failed")) => "failed",
        _ if answer_absence == Some(AnswerAbsenceReason::ErrorResultEvent) => "failed",
        ("cancelled", _) | ("completed", Some("cancelled")) => "cancelled",
        ("completed", None | Some("success"))
            if answer.is_some() && blocked != Some(true) && unresolved_items.is_empty() =>
        {
            "success"
        }
        _ => "partial",
    };
    Ok(TerminalDetails {
        answer,
        answer_absence,
        status,
        summary,
        artifacts,
        unresolved_items,
        blocked,
        next_human_action,
        attempted_methods,
    })
}

#[cfg(test)]
#[path = "input_result_tests.rs"]
mod tests;

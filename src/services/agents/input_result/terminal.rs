use std::num::NonZeroU64;

use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::db::session_transcripts::headless_final_message;
use crate::db::turns::{OriginReceipt, TerminalOutcome};
use crate::utils::format::is_no_reply_only;

#[derive(Debug, PartialEq, Eq)]
pub struct FinalAnswer {
    pub text: String,
    pub boundary: Value,
    pub source: &'static str,
}

pub async fn final_answer(
    pool: &PgPool,
    agent_id: &str,
    origin_id: &str,
    receipt: &OriginReceipt,
) -> Result<Option<FinalAnswer>, String> {
    let Some((provider, key)) = answer_proof(receipt, agent_id, origin_id) else {
        return Ok(None);
    };
    let Some(channel) = discord_channel(&receipt.turn_id) else {
        return Ok(None);
    };
    if receipt.terminal_outcome == TerminalOutcome::Empty.as_str() {
        return Ok(None);
    }
    let read = |sql| {
        sqlx::query_scalar::<_, Value>(sql)
            .bind(&receipt.turn_id)
            .bind(channel)
            .bind(agent_id)
            .bind(provider)
            .bind(key)
    };
    let read_failed = |error: sqlx::Error| format!("read final answer record failed: {error}");
    let live = read(
        "SELECT events_json FROM session_transcripts WHERE turn_id=$1 AND channel_id=$2
           AND agent_id=$3 AND provider=$4 AND input_result_key=$5",
    )
    .fetch_optional(pool)
    .await
    .map_err(read_failed)?;
    let events = match live {
        Some(events) => events,
        None => {
            let mut rows = read(
                "SELECT events_json FROM session_transcripts_archive WHERE turn_id=$1
                   AND channel_id=$2 AND agent_id=$3 AND provider=$4 AND input_result_key=$5
                   LIMIT 2",
            )
            .fetch_all(pool)
            .await
            .map_err(read_failed)?;
            if rows.len() != 1 {
                return Ok(None);
            }
            rows.pop().expect("one matching archive transcript")
        }
    };
    Ok(final_answer_in(&receipt.turn_id, provider, &events))
}

fn answer_proof<'a>(
    receipt: &'a OriginReceipt,
    agent_id: &str,
    origin_id: &str,
) -> Option<(&'a str, &'a str)> {
    let proof = receipt.input_result_proof.as_ref()?;
    let key = proof.get("key")?.as_str().filter(|key| !key.is_empty())?;
    let provider = proof.get("provider")?.as_str()?;
    let agent_matches = match proof.get("agent_id")? {
        Value::Null => true,
        value => value.as_str() == Some(agent_id),
    };
    let consumed = proof
        .get("origins")?
        .as_array()?
        .iter()
        .any(|id| id.as_str() == Some(origin_id));
    (agent_matches && consumed && matches!(provider, "antigravity" | "claude" | "codex"))
        .then_some((provider, key))
}

fn discord_channel(turn_id: &str) -> Option<&str> {
    let (channel, message) = turn_id.strip_prefix("discord:")?.split_once(':')?;
    channel.parse::<NonZeroU64>().ok()?;
    message.parse::<NonZeroU64>().ok()?;
    Some(channel)
}

pub(super) fn final_answer_in(
    turn_id: &str,
    provider: &str,
    events: &Value,
) -> Option<FinalAnswer> {
    let events = events.as_array()?;
    let kind =
        |event: &Value, expected: &str| event.get("kind").and_then(Value::as_str) == Some(expected);
    let mut results = events
        .iter()
        .enumerate()
        .filter(|(_, event)| kind(event, "result"));
    let (index, event) = results.next()?;
    if results.next().is_some()
        || event.get("is_error").and_then(Value::as_bool) == Some(true)
        || event.get("status").and_then(Value::as_str) != Some("success")
    {
        return None;
    }
    let result = event.get("content").and_then(Value::as_str)?;
    if result.trim().is_empty() || is_no_reply_only(result) {
        return None;
    }
    let mut boundary = json!({"turn_id": turn_id, "result_event_index": index});
    let (text, source) = match provider {
        "antigravity" => (result, "agy_terminal_result"),
        "claude" => (
            headless_final_message(true, result, None)?,
            "claude_terminal_result",
        ),
        "codex" => {
            let last = events[..index]
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, event)| kind(event, "assistant"))
                .find_map(|(i, event)| {
                    let text = event.get("content")?.as_str()?.trim();
                    (!text.is_empty()).then_some((i, text))
                });
            if let Some((i, text)) = last {
                let prefix = result.trim_end().strip_suffix(text)?;
                let separated = prefix
                    .chars()
                    .rev()
                    .take_while(|ch| ch.is_whitespace())
                    .filter(|&ch| ch == '\n')
                    .take(2)
                    .count()
                    == 2;
                if !prefix.is_empty() && !separated {
                    return None;
                }
                boundary["assistant_event_index"] = json!(i);
            }
            let text = headless_final_message(false, result, last.map(|(_, text)| text))?;
            (text, "codex_terminal_message")
        }
        _ => return None,
    };
    (!is_no_reply_only(text)).then(|| FinalAnswer {
        text: text.to_owned(),
        boundary,
        source,
    })
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AnswerReport {
    status: Option<String>,
    summary: Option<String>,
    artifacts: Vec<String>,
    unresolved_items: Vec<String>,
}

pub struct TerminalDetails {
    pub status: &'static str,
    pub summary: Option<String>,
    pub artifacts: Vec<String>,
    pub unresolved_items: Vec<String>,
}

pub fn terminal_details(outcome: &str, answer: Option<&FinalAnswer>) -> TerminalDetails {
    let mut report = answer
        .and_then(|answer| serde_json::from_str::<AnswerReport>(&answer.text).ok())
        .unwrap_or_default();
    report.artifacts.retain(|item| !item.trim().is_empty());
    report
        .unresolved_items
        .retain(|item| !item.trim().is_empty());
    let partial =
        report.status.as_deref() == Some("partial") || !report.unresolved_items.is_empty();
    let status = match outcome {
        "cancelled" => "cancelled",
        "completed" | "failed" if partial => "partial",
        "completed" | "empty" => "success",
        _ => "failed",
    };
    TerminalDetails {
        status,
        summary: report
            .summary
            .filter(|summary| !summary.trim().is_empty())
            .or_else(|| answer.map(|answer| answer.text.chars().take(240).collect())),
        artifacts: report.artifacts,
        unresolved_items: report.unresolved_items,
    }
}

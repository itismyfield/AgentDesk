use crate::db::{
    session_transcripts::headless_final_message,
    turns::{OriginReceipt, TerminalOutcome},
};
use serde_json::{Value, json};
use sqlx::PgPool;

#[derive(Debug, PartialEq, Eq)]
pub struct FinalAnswer {
    pub text: String,
    pub boundary: Value,
    pub source: &'static str,
}

pub struct TerminalDetails {
    pub answer: Option<FinalAnswer>,
    pub status: &'static str,
    pub summary: Option<String>,
    pub artifacts: Vec<Value>,
    pub unresolved_items: Vec<String>,
    pub blocked: Option<bool>,
    pub next_human_action: Option<String>,
}

pub(super) fn final_answer_in(
    turn_id: &str,
    provider: Option<&str>,
    events: &Value,
) -> Option<FinalAnswer> {
    let provider = provider?;
    let message = headless_final_message(provider, events)?;
    let source = match provider {
        "antigravity" => "agy_terminal_result",
        "claude" => "claude_terminal_result",
        "codex" => "codex_terminal_message",
        _ => return None,
    };
    let mut boundary = json!({"turn_id":turn_id,"result_event_index":message.result_event_index});
    if let Some(index) = message.assistant_event_index {
        boundary["assistant_event_index"] = json!(index);
    }
    Some(FinalAnswer {
        text: message.text.to_owned(),
        boundary,
        source,
    })
}

async fn verified_answer(
    pool: &PgPool,
    receipt: &OriginReceipt,
    agent_id: &str,
) -> Result<Option<FinalAnswer>, String> {
    let provider = receipt.provider.as_deref();
    if receipt.terminal_outcome != TerminalOutcome::Completed.as_str()
        || !matches!(provider, Some("claude" | "codex" | "antigravity"))
    {
        return Ok(None);
    }
    let destination = (receipt.turn_id.strip_prefix("discord:"))
        .and_then(|rest| rest.split(':').next())
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or(&receipt.channel_id);
    let rows: Vec<Option<Value>> = sqlx::query_scalar(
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
    Ok(match rows.as_slice() {
        [Some(events)] => final_answer_in(&receipt.turn_id, provider, events),
        _ => None,
    })
}

pub async fn terminal_details(
    pool: &PgPool,
    receipt: &OriginReceipt,
    agent_id: &str,
) -> Result<TerminalDetails, String> {
    let answer = verified_answer(pool, receipt, agent_id).await?;
    let declaration = answer
        .as_ref()
        .and_then(|a| serde_json::from_str::<Value>(&a.text).ok())
        .filter(|v| {
            [
                "status",
                "summary",
                "artifacts",
                "unresolved_items",
                "blocked",
                "next_human_action",
            ]
            .iter()
            .any(|key| v.get(*key).is_some())
        });
    let field = |key: &str| declaration.as_ref().and_then(|v| v.get(key));
    let text = |v: &Value| {
        v.as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    let summary = match &declaration {
        Some(_) => field("summary").and_then(text),
        None => answer.as_ref().map(|a| a.text.clone()),
    };
    let artifacts = field("artifacts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|v| v.is_object() || v.as_str().is_some_and(|s| !s.trim().is_empty()))
        .cloned()
        .collect();
    let unresolved_items: Vec<_> = field("unresolved_items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(text)
        .collect();
    let declared_status = field("status").and_then(Value::as_str);
    let blocked = if declared_status == Some("blocked") {
        Some(true)
    } else {
        field("blocked").and_then(Value::as_bool)
    };
    let next_human_action = field("next_human_action").and_then(text);
    let status = match (receipt.terminal_outcome.as_str(), declared_status) {
        ("failed", _) | ("completed", Some("failed")) => "failed",
        ("cancelled", _) | ("completed", Some("cancelled")) => "cancelled",
        ("completed", None | Some("success"))
            if blocked != Some(true) && unresolved_items.is_empty() =>
        {
            "success"
        }
        _ => "partial",
    };
    Ok(TerminalDetails {
        answer,
        status,
        summary,
        artifacts,
        unresolved_items,
        blocked,
        next_human_action,
    })
}

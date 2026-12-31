use serde_json::{Value, json};
use sqlx::PgPool;

use super::delegation::DelegationOrigin;
pub use super::origin_metadata::{MAX_ORIGIN_ID_LEN, metadata_origin_id, metadata_receipt_origins};
use super::origin_metadata::{ORIGIN_PREFIX, REFERENCE_FIELD, raw_metadata_origin};
use crate::db::agents::AgentChannelBindings;
pub use crate::db::session_transcripts::AnswerAbsenceReason;
use crate::db::session_transcripts::headless_final_message;
use crate::db::turns::{OriginReceipt, TerminalOutcome, find_agent_input_receipt};
use crate::domain::provider::ProviderKind;

pub fn validate_public_origin(origin_id: Option<&str>) -> Result<(), &'static str> {
    if origin_id.is_some_and(|origin| origin.trim().starts_with(ORIGIN_PREFIX)) {
        return Err("origin_id_reserved");
    }
    Ok(())
}

pub fn start_metadata_with_origin(
    metadata: Option<Value>,
    origin_id: Option<&str>,
) -> Result<Option<Value>, &'static str> {
    validate_public_origin(origin_id)?;
    validate_public_origin(raw_metadata_origin(metadata.as_ref()))?;
    place_start_origin(metadata, origin_id)
}

pub(super) fn start_metadata_with_delegation(
    metadata: Option<Value>,
    origin: &DelegationOrigin,
) -> Result<Option<Value>, &'static str> {
    place_start_origin(metadata, Some(&origin.id()))
}

fn place_start_origin(
    mut metadata: Option<Value>,
    origin_id: Option<&str>,
) -> Result<Option<Value>, &'static str> {
    if let Some(fields) = metadata.as_mut().and_then(Value::as_object_mut) {
        fields.remove(REFERENCE_FIELD);
    }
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
    use ProviderKind::{Antigravity, Claude, Codex};
    let mut seen = std::collections::HashSet::new();
    let bound = match delegated {
        Some(worker) if worker.own_thread => Vec::new(),
        _ => bindings.all_channels(),
    };
    let bound = bound.iter().filter_map(|c| resolve_channel(c));
    bound
        .chain(delegated.map(|worker| worker.id))
        .filter(|id| seen.insert(*id))
        .flat_map(|channel_id| {
            let named = bindings.provider_for_channel(|c| resolve_channel(c) == Some(channel_id));
            let providers = named.map_or_else(|| vec![Claude, Codex, Antigravity], |p| vec![p]);
            providers.into_iter().map(move |provider| OriginChannel {
                provider: provider.as_str().to_string(),
                channel_id,
            })
        })
        .collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputResult {
    Running {
        channel_id: u64,
        execution_id: String,
    },
    Terminal(OriginReceipt),
    Retained(OriginReceipt),
    Accepted {
        channel_id: u64,
    },
}

pub(super) fn observed_request_stage(
    result: Option<&InputResult>,
) -> Option<super::delegation::RequestStage> {
    use super::delegation::RequestStage;
    match result {
        Some(InputResult::Accepted { .. } | InputResult::Running { .. }) => {
            Some(RequestStage::Queued)
        }
        Some(InputResult::Terminal(receipt))
            if receipt.terminal_outcome == TerminalOutcome::Completed.as_str() =>
        {
            Some(RequestStage::Read)
        }
        _ => None,
    }
}

impl From<OriginReceipt> for InputResult {
    fn from(receipt: OriginReceipt) -> Self {
        match receipt.retained_reason {
            Some(_) => Self::Retained(receipt),
            None => Self::Terminal(receipt),
        }
    }
}

pub async fn lookup(
    pool: &PgPool,
    agent_id: &str,
    origin_id: &str,
    channels: &[OriginChannel],
) -> Result<Option<InputResult>, String> {
    let held = held(origin_id, channels);
    let channel_ids: Vec<String> = channels
        .iter()
        .map(|channel| channel.channel_id.to_string())
        .collect();
    let owed = matches!(
        held,
        Ok(Some(InputResult::Terminal(_) | InputResult::Retained(_)))
    );
    match find_agent_input_receipt(pool, origin_id, agent_id, &channel_ids).await {
        Ok(Some(receipt)) => Ok(Some(receipt.into())),
        Err(error) if !owed => Err(error.to_string()),
        _ => held,
    }
}

fn held(origin_id: &str, channels: &[OriginChannel]) -> Result<Option<InputResult>, String> {
    use crate::services::agy_acp::dialect::Dialect;
    use crate::services::tui_o::store::agy_delivery::running_input;
    use crate::services::turn_orchestrator::{Waiting, waiting_origin};
    let mut surveyed = std::collections::HashSet::new();
    for channel in channels {
        let id = channel.channel_id;
        match waiting_origin(&channel.provider, id, origin_id)? {
            Some(Waiting::Accepted) => return Ok(Some(InputResult::Accepted { channel_id: id })),
            Some(Waiting::Running { message_id }) => return Ok(Some(running(id, message_id))),
            Some(Waiting::Owed(owed)) => {
                let at = chrono::DateTime::from_timestamp_millis(owed.at_ms as i64)
                    .ok_or("owed receipt instant out of range")?;
                let receipt = OriginReceipt {
                    consumed_origin_ids: vec![origin_id.to_owned()],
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
        if Dialect::named(&channel.provider).is_none() || !surveyed.insert(id) {
            continue;
        }
        let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
        let recorded = running_input(&root, id, origin_id)
            .map_err(|error| format!("agy delivery journal unreadable: {error:?}"))?;
        if let Some(message) = recorded {
            return Ok(Some(running(id, message.get())));
        }
    }
    Ok(None)
}

pub(super) async fn overdue_reason(
    pool: &PgPool,
    origin: &DelegationOrigin,
    worker: u64,
    parent: Option<u64>,
    receipt: Option<&OriginReceipt>,
    waiting: bool,
) -> anyhow::Result<Option<&'static str>> {
    use crate::services::cluster::intake_router_hook::{
        SessionOwnerResolution, resolve_session_owner,
    };
    use crate::services::cluster::node_registry::resolve_self_instance_id_without_config;
    use crate::services::turn_orchestrator::ChannelMailboxRegistry;
    if receipt.is_some_and(|r| r.terminal_outcome != "completed" || r.retained_reason.is_some()) {
        return Ok(None);
    }
    let provider = match receipt.and_then(|r| r.provider.clone()) {
        Some(provider) => provider,
        None => crate::db::agents::load_agent_channel_bindings_pg(pool, &origin.worker_agent)
            .await?
            .and_then(|b| {
                b.provider_for_channel(|c| resolve_channel(c) == Some(parent.unwrap_or(worker)))
            })
            .map(|p| p.as_str().to_owned())
            .unwrap_or_default(),
    };
    let target = OriginChannel {
        provider,
        channel_id: worker,
    };
    let running = if receipt.is_none() {
        match held(&origin.reference(), std::slice::from_ref(&target)) {
            Ok(Some(InputResult::Running { execution_id, .. })) => Some(execution_id),
            Ok(Some(InputResult::Retained(_) | InputResult::Terminal(_))) => return Ok(None),
            _ => None,
        }
    } else {
        None
    };
    let channel = worker.to_string();
    let ttl = crate::config::snapshot()
        .map_or_else(crate::config::default_cluster_lease_ttl_secs, |config| {
            config.cluster.lease_ttl_secs
        });
    let owner = resolve_session_owner(
        pool,
        &target.provider,
        &channel,
        &resolve_self_instance_id_without_config(),
        ttl,
        false,
    )
    .await
    .map_err(anyhow::Error::msg)?;
    if matches!(owner, SessionOwnerResolution::StaleOwners { .. }) {
        return Ok(Some("다른 컴퓨터가 소식 없음"));
    }
    let mut nonce = None;
    if let Some(turn) = &running
        && let Some(handle) =
            ChannelMailboxRegistry::global_handle(crate::domain::ids::ChannelId::new(worker))
        && let Ok(active) = handle.try_snapshot().await
        && let Some(message) = active.active_user_message_id
        && *turn == format!("discord:{worker}:{}", message.get())
    {
        nonce = active.active_turn_nonce;
    }
    let turn = running
        .as_deref()
        .or_else(|| receipt.map(|r| r.turn_id.as_str()));
    if let Some(turn) = turn && sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (
            SELECT FROM sessions s JOIN kv_meta k ON k.setting_name='session_choice'
              AND k.scope_key=s.hosted_execution->>'execution_nonce'
            WHERE s.active_turn_nonce=$4 AND s.channel_id=$1 AND s.provider=$2 AND s.closed_at IS NULL
              AND s.hosted_execution->>'state' IN ('pending','bound')
              AND CASE WHEN k.setting_name='session_choice' THEN k.value::jsonb->>'state'='open'
                AND k.value::jsonb->>'channel'=$1 AND k.value::jsonb->>'provider'=$2
                AND k.value::jsonb->>'message' ~ '^[1-9][0-9]*$'
                AND k.value::jsonb#>>'{prompt,nonblocking}' IS DISTINCT FROM 'true' END
            UNION ALL
            SELECT FROM decision_requests d WHERE d.closed_at IS NULL
              AND (d.expires_at IS NULL OR d.expires_at>now())
              AND NOT EXISTS (SELECT FROM decision_input_events e WHERE e.request_id=d.request_id AND e.kind='selection')
              AND (EXISTS (SELECT FROM stage_runs r WHERE r.id=d.stage_run_id AND r.evidence->>'turn_id'=$3
                      AND r.state<>'settled' AND r.revoked_at IS NULL)
                OR EXISTS (SELECT FROM routine_runs rr WHERE rr.decision_request_id=d.request_id
                      AND rr.turn_id=$3 AND rr.status='paused')))"
    ).bind(channel).bind(target.provider).bind(turn).bind(nonce).fetch_one(pool).await? {
        return Ok(Some("물음이 방치됨"));
    }
    Ok(Some(if receipt.is_some() && !waiting {
        "끝났는데 결과가 안 옴"
    } else {
        "진행 없음"
    }))
}

fn running(channel_id: u64, message: u64) -> InputResult {
    InputResult::Running {
        channel_id,
        execution_id: format!("discord:{channel_id}:{message}"),
    }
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
    pub(super) declared: bool,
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
    if !matches!(provider, "antigravity" | "claude" | "codex") {
        return Err(AnswerAbsenceReason::ResultUnverified);
    }
    let message = headless_final_message(provider, events)?;
    let source = match (provider, message.result_event_index) {
        ("antigravity", _) => "agy_terminal_result",
        ("codex", _) => "codex_terminal_message",
        (_, Some(_)) => "claude_terminal_result",
        (_, None) => "claude_terminal_message",
    };
    let mut boundary = json!({"turn_id":turn_id});
    if let Some(index) = message.result_event_index {
        boundary["result_event_index"] = json!(index);
    }
    if let Some(index) = message.assistant_event_index {
        boundary["assistant_event_index"] = json!(index);
    }
    Ok(FinalAnswer {
        text: message.text.to_owned(),
        boundary,
        source,
    })
}

pub(super) async fn transcript_events(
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
            SELECT channel_id, provider, agent_id, events_json FROM transcript_records WHERE turn_id = $1
         ), candidates AS (
            SELECT * FROM live UNION ALL (
                SELECT channel_id, provider, agent_id, events_json FROM archived_transcript_records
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

fn take_line<'a>(input: &mut &'a str) -> &'a str {
    let (line, rest) = input.split_once('\n').unwrap_or((*input, ""));
    *input = rest;
    line
}

fn take_result_block(input: &mut &str) -> Option<Value> {
    let start = *input;
    let line = take_line(input);
    if line.starts_with(['{', '[']) {
        let mut stream = serde_json::Deserializer::from_str(start).into_iter::<Value>();
        let value = match stream.next()? {
            Ok(value) => value,
            Err(error) => {
                for _ in 1..error.line() {
                    take_line(input);
                }
                return None;
            }
        };
        *input = &start[stream.byte_offset()..];
        return take_line(input).trim().is_empty().then_some(value);
    }
    let header = line.trim();
    let marker @ ('`' | '~') = header.chars().next()? else {
        return None;
    };
    let language = header.trim_start_matches(marker);
    let width = header.len() - language.len();
    if width < 3 {
        return None;
    }
    let body = *input;
    while !input.is_empty() {
        let end = body.len() - input.len();
        let closing = take_line(input).trim();
        if closing.len() >= width && closing.trim_start_matches(marker).is_empty() {
            if line.starts_with(marker) && ["", "json"].contains(&language.trim()) {
                return serde_json::from_str(&body[..end]).ok();
            }
            break;
        }
    }
    None
}

pub(super) fn declaration(text: &str) -> Option<Value> {
    const FIELDS: [&str; 6] = [
        "summary",
        "artifacts",
        "unresolved_items",
        "blocked",
        "next_human_action",
        "attempted_methods",
    ];
    if !text.contains('{') {
        return None;
    }
    let has_fields = |value: &Value| FIELDS.iter().any(|key| value.get(*key).is_some());
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        return (value.get("status").is_some() || has_fields(&value)).then_some(value);
    }

    let mut input = text;
    let mut found = None;
    while !input.is_empty() {
        let offset = text.len() - input.len();
        let Some(mut value) = take_result_block(&mut input).filter(has_fields) else {
            continue;
        };
        let Some("success" | "failed" | "cancelled" | "blocked") =
            value.get("status").and_then(Value::as_str)
        else {
            continue;
        };
        if found.is_some() {
            return None;
        }
        let explanation = match (text[..offset].trim(), input.trim()) {
            ("", after) => after,
            (before, "") => before,
            _ => return None,
        };
        if !explanation.is_empty() {
            value["summary"] = Value::String(explanation.to_owned());
        }
        found = Some(value);
    }
    found
}

fn last_declaration(events: &Value) -> Option<Value> {
    let kind = |event: &Value| event["kind"].as_str().map(str::to_owned);
    (events.as_array()?.iter().rev())
        .take_while(|event| kind(event).as_deref() != Some("user"))
        .filter(|event| matches!(kind(event).as_deref(), Some("assistant" | "result")))
        .find_map(|event| declaration(event["content"].as_str()?))
}

const RECORD_GRACE: chrono::Duration = chrono::Duration::seconds(120);

pub fn awaits_record(receipt: &OriginReceipt, details: &TerminalDetails) -> bool {
    details.answer_absence == Some(AnswerAbsenceReason::RecordMissing)
        && chrono::Utc::now() - receipt.terminal_confirmed_at < RECORD_GRACE
}

pub async fn terminal_details(
    pool: &PgPool,
    receipt: &OriginReceipt,
    agent_id: &str,
) -> Result<TerminalDetails, String> {
    let events = transcript_events(pool, receipt, agent_id).await?;
    details_from_events(receipt, &events)
}

fn isolated(events: &[Value]) -> bool {
    events.iter().enumerate().all(|(index, e)| {
        if e["kind"] == "task" && e["status"] == "completed" {
            return e["span_id"].as_str().is_some_and(|id| {
                !id.trim().is_empty()
                    && events[..index]
                        .iter()
                        .any(|call| call["kind"] == "tool_use" && call["span_id"] == id)
            });
        }
        e["kind"] != "user"
    })
}

pub async fn imessage_answer(
    pool: &PgPool,
    row: &crate::db::imsg_reply::Obligation,
) -> Option<String> {
    let data = row.admission_result.as_ref()?;
    if data["unsupported"] == true {
        return Some("지금은 글자 메시지만 전달할 수 있어요.".into());
    }
    let r = find_agent_input_receipt(
        pool,
        &row.origin_id,
        &row.agent_id,
        std::slice::from_ref(&row.channel_id),
    )
    .await
    .ok()??;
    let events = transcript_events(pool, &r, &row.agent_id).await.ok()?;
    let own = r.channel_id == row.channel_id
        && Some(&r.turn_id) == row.admitted_turn_id.as_ref()
        && r.provider.as_deref() == data["target"]["provider"].as_str()
        && r.consumed_origin_ids.iter().all(|v| v == &row.origin_id)
        && events
            .as_ref()
            .ok()
            .and_then(Value::as_array)
            .is_some_and(|v| isolated(v));
    let result = details_from_events(&r, &events).ok()?;
    if awaits_record(&r, &result) {
        return None;
    }
    if own
        && result.status == "success"
        && let Some(answer) = result.answer
    {
        let body = crate::utils::redact::redact_known_secrets(&answer.text);
        let tags = regex::Regex::new(r"<(?:@|#|/)[^>\n]+>|@(?:everyone|here)\b").ok()?;
        let clean = tags.replace_all(&body, "");
        if !clean.trim().is_empty() {
            return Some(clean.trim().chars().take(1500).collect());
        }
    }
    Some("디스코드에서 확인해 주세요.".into())
}

pub(super) fn details_from_events(
    receipt: &OriginReceipt,
    events: &Result<Value, AnswerAbsenceReason>,
) -> Result<TerminalDetails, String> {
    let completed = receipt.terminal_outcome == TerminalOutcome::Completed.as_str();
    let answer = match events {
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
        declared: declaration.is_some(),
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

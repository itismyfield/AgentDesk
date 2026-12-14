//! A delegation: a handoff whose origin names the requesting channel, with `[상태]`/`[중단]` controls
//! and one result card per ended run its records back; `/message` reports are not checked.

use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;

use super::input_result::{
    AnswerState, InputResult, WorkerResultProjection, WorkerStatus, project_worker_result,
};
pub use super::origin_metadata::{
    HandoffOrigin, handoff_origin, names_delegation, request_fingerprint, validate_delegated_start,
};
use super::origin_metadata::{
    ORIGIN_PREFIX, REFERENCE_PREFIX, is_receipt_reference, receipt_reference, valid_worker,
};
use crate::config::{AgentChannel, Config};
use crate::db::turns::OriginReceipt;
use crate::domain::outbound::outbox::OutboxMessage;
use crate::services::channel_roles::config_projection::find_channel_binding;
use crate::services::provider::ProviderKind;

const NONCE_LEN: usize = 16;
/// Discord rejects a component whose custom_id is longer.
const CUSTOM_ID_MAX: usize = 100;
const STATUS_TAG: &str = "dlg-status";
const ACCEPT_DEDUPE_PREFIX: &str = "delegation-accept:";
const RESULT_DEDUPE_PREFIX: &str = "delegation-result:";
const ACCEPT_REASON: &str = crate::services::message_outbox::routine_incident::DELEGATION_ACCEPT;
const RESULT_REASON: &str = crate::services::message_outbox::routine_incident::DELEGATION_RESULT;
/// Receipts older than this are left alone. It stays inside outbox retention, so a card that was
/// sent and later pruned is never posted again.
const PUBLISH_WINDOW_HOURS: i32 = 24;
const PUBLISH_BATCH: i64 = 32;
const ANSWER_PREVIEW_CHARS: usize = 1500;

/// The public input ID and the route needed by the requesting channel's card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationOrigin {
    pub requester_channel: u64,
    pub worker_agent: String,
    nonce: String,
    caller_id: Option<String>,
}

impl DelegationOrigin {
    pub(super) fn new(requester_channel: u64, worker_agent: &str) -> Result<Self, &'static str> {
        let nonce = uuid::Uuid::new_v4().simple().to_string()[..NONCE_LEN].to_string();
        let worker_agent = worker_agent.trim().to_string();
        let origin = Self {
            requester_channel,
            worker_agent,
            nonce,
            caller_id: None,
        };
        // Every id minted must come back unchanged from a button's custom_id.
        match parse_click(&Click::Status.custom_id(&origin)) {
            Some((_, CardOrigin::Minted(parsed))) if parsed == origin => Ok(origin),
            _ => Err("delegation_worker_id_unsupported"),
        }
    }

    pub fn id(&self) -> String {
        if let Some(id) = &self.caller_id {
            return id.clone();
        }
        let (channel, nonce) = (self.requester_channel, &self.nonce);
        format!("{ORIGIN_PREFIX}{channel}:{nonce}:{}", self.worker_agent)
    }

    pub fn card_id_text(&self) -> String {
        self.id()
            .replace('`', "＇")
            .replace('@', "＠")
            .replace('<', "‹")
            .replace('>', "›")
            .replace(['\r', '\n'], " ")
    }

    pub fn parse(origin: &str) -> Option<Self> {
        let mut parts = origin.strip_prefix(ORIGIN_PREFIX)?.splitn(3, ':');
        let (channel, nonce, agent) = (parts.next()?, parts.next()?, parts.next()?);
        let digits = !channel.is_empty() && channel.bytes().all(|b| b.is_ascii_digit());
        let requester_channel = channel.parse::<u64>().ok().filter(|id| digits && *id > 0)?;
        let nonce_ok = nonce.len() == NONCE_LEN
            && nonce
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        (nonce_ok && valid_worker(agent)).then(|| Self {
            requester_channel,
            worker_agent: agent.to_string(),
            nonce: nonce.to_string(),
            caller_id: None,
        })
    }
}

/// A delegation handoff: its origin and the provider whose bot runs the requesting channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegation {
    pub origin: DelegationOrigin,
    pub requester_provider: ProviderKind,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CallerRoute {
    origin_id: String,
    requester_agent: String,
    requester_channel: u64,
    requester_provider: String,
    worker_agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<ReservedRun>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct DelegationIncarnation {
    pub owner: String,
    pub generation: u64,
    pub turn_nonce: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExactStop {
    pub origin_id: String,
    pub execution_id: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ForwardedExactStop {
    pub input: ExactStop,
    pub incarnation: DelegationIncarnation,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReservedRun {
    pub channel: u64,
    pub provider: String,
    pub execution: String,
    pub fingerprint: String,
    pub owner_only: bool,
    pub owner: String,
    #[serde(default)]
    pub incarnation: Option<DelegationIncarnation>,
    reserved_at: chrono::DateTime<chrono::Utc>,
    #[serde(default)]
    start: Option<String>,
    #[serde(default)]
    accepted: Option<String>,
}

impl ReservedRun {
    pub fn new(
        channel: u64,
        provider: String,
        execution: String,
        fingerprint: String,
        owner_only: bool,
    ) -> Self {
        Self {
            channel,
            provider,
            execution,
            fingerprint,
            owner_only,
            owner: crate::services::cluster::node_registry::resolve_self_instance_id_without_config(
            ),
            incarnation: None,
            reserved_at: chrono::Utc::now(),
            start: None,
            accepted: None,
        }
    }

    pub fn message(&self) -> Option<u64> {
        let prefix = format!("discord:{}:", self.channel);
        self.execution
            .strip_prefix(&prefix)?
            .parse::<u64>()
            .ok()
            .filter(|id| *id > 0)
    }
}

impl CallerRoute {
    pub(super) fn unreserved(
        origin_id: String,
        (requester, channel, provider): (&str, u64, &ProviderKind),
        worker: &str,
    ) -> Self {
        Self {
            origin_id,
            requester_agent: requester.to_owned(),
            requester_channel: channel,
            requester_provider: provider.as_str().to_owned(),
            worker_agent: worker.to_owned(),
            run: None,
        }
    }

    pub fn origin(&self) -> DelegationOrigin {
        DelegationOrigin::parse(&self.origin_id).unwrap_or_else(|| DelegationOrigin {
            requester_channel: self.requester_channel,
            worker_agent: self.worker_agent.clone(),
            nonce: String::new(),
            caller_id: Some(self.origin_id.clone()),
        })
    }

    pub fn delegation(&self) -> Delegation {
        Delegation {
            origin: self.origin(),
            requester_provider: ProviderKind::from_str_or_unsupported(&self.requester_provider),
        }
    }

    fn key(&self) -> String {
        receipt_reference(&self.origin_id)
    }

    pub(super) fn same_requester_and_worker(
        &self,
        origin: &str,
        requester: &str,
        worker: &str,
    ) -> bool {
        self.origin_id == origin && self.requester_agent == requester && self.worker_agent == worker
    }

    pub fn evidence_ref(&self) -> String {
        self.key()
    }

    pub async fn reserve(mut self, pool: &PgPool, run: ReservedRun) -> Result<Self, &'static str> {
        let fingerprint = run.fingerprint.clone();
        let key = self.key();
        self.run = Some(run);
        sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2::JSONB::TEXT) ON CONFLICT (key) DO NOTHING")
            .bind(&key)
            .bind(sqlx::types::Json(&self))
            .execute(pool)
            .await
            .map_err(|_| "delegation_route_unavailable")?;
        let stored = read_route(pool, &key)
            .await
            .map_err(|_| "delegation_route_unavailable")?
            .ok_or("delegation_route_unavailable")?;
        if !stored.same_requester_and_worker(
            &self.origin_id,
            &self.requester_agent,
            &self.worker_agent,
        ) || stored
            .run
            .as_ref()
            .is_none_or(|run| run.fingerprint != fingerprint)
        {
            return Err("origin_id_conflict");
        }
        Ok(stored)
    }

    pub async fn begin(&self, pool: &PgPool) -> Result<Option<String>, sqlx::Error> {
        let claim = uuid::Uuid::new_v4().simple().to_string();
        let changed = sqlx::query(
            "UPDATE kv_meta SET value = jsonb_set(value::jsonb, '{run,start}', to_jsonb($2::text))::text
              WHERE key = $1 AND value::jsonb#>>'{run,execution}' = $3
                AND value::jsonb#>>'{run,start}' IS NULL
                AND value::jsonb#>>'{run,accepted}' IS NULL",
        )
        .bind(self.key())
        .bind(&claim)
        .bind(self.run.as_ref().map(|run| run.execution.as_str()))
        .execute(pool)
        .await?
        .rows_affected();
        Ok((changed == 1).then_some(claim))
    }

    pub async fn accept(&self, pool: &PgPool, status: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE kv_meta SET value = jsonb_set(value::jsonb, '{run,accepted}', to_jsonb($2::text))::text
              WHERE key = $1 AND value::jsonb#>>'{run,execution}' = $3
                AND value::jsonb#>>'{run,accepted}' IS NULL",
        )
        .bind(self.key())
        .bind(status)
        .bind(self.run.as_ref().map(|run| run.execution.as_str()))
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn release_unstarted(&self, pool: &PgPool, claim: String) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE kv_meta SET value = (value::jsonb #- '{run,start}' #- '{run,incarnation}')::text
             WHERE key = $1 AND value::jsonb#>>'{run,start}' = $2
               AND value::jsonb#>>'{run,accepted}' IS NULL",
        )
        .bind(self.key())
        .bind(claim)
        .execute(pool)
        .await?;
        Ok(())
    }

    pub async fn admitted(&self, pool: &PgPool) -> Result<Option<&str>, String> {
        let Some(run) = &self.run else {
            return Ok(None);
        };
        if let Some(accepted) = run.accepted.as_deref() {
            return Ok(Some(accepted));
        }
        if run.incarnation.is_some() {
            return Ok(Some("accepted"));
        }
        Ok(self.input_result(pool).await?.map(|result| match result {
            InputResult::Accepted { .. } => "accepted",
            InputResult::Running { .. } | InputResult::Terminal(_) => "started",
        }))
    }

    pub async fn committed_receipt(&self, pool: &PgPool) -> Result<Option<OriginReceipt>, String> {
        let Some(run) = &self.run else {
            return Ok(None);
        };
        let exact = self.evidence_ref();
        sqlx::query_as(
            "SELECT turn_id, channel_id, terminal_outcome, terminal_confirmed_at FROM (
             SELECT turn_id, channel_id, provider, agent_id, consumed_origin_ids, terminal_outcome, terminal_confirmed_at, 0 AS tier
             FROM turns WHERE turn_id = $1
             UNION ALL
             SELECT turn_id, channel_id, provider, agent_id, consumed_origin_ids, terminal_outcome, terminal_confirmed_at, 1 AS tier
             FROM turns_archive WHERE turn_id = $1
             ) t WHERE channel_id = $2 AND provider = $3 AND (agent_id IS NULL OR agent_id = $4)
               AND consumed_origin_ids @> ARRAY[$5, $6]::text[]
               AND terminal_outcome IS NOT NULL AND terminal_confirmed_at IS NOT NULL
             ORDER BY tier, terminal_confirmed_at LIMIT 1",
        )
        .bind(&run.execution)
        .bind(run.channel.to_string())
        .bind(&run.provider)
        .bind(&self.worker_agent)
        .bind(&self.origin_id)
        .bind(exact)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())
    }

    pub fn matches_live(
        &self,
        (provider, channel, logical_channel, message): (&str, u64, u64, u64),
        origins: &[String],
    ) -> bool {
        let Some(run) = &self.run else {
            return false;
        };
        run.message() == Some(message)
            && channel == run.channel
            && logical_channel == run.channel
            && provider == run.provider
            && origins.contains(&self.origin_id)
            && origins.contains(&self.evidence_ref())
    }

    pub fn is_worker(&self, worker: &str) -> bool {
        self.worker_agent == worker
    }

    pub async fn input_result(&self, pool: &PgPool) -> Result<Option<InputResult>, String> {
        use crate::services::turn_orchestrator::{Waiting, waiting_origin};
        let Some(run) = &self.run else {
            return Ok(None);
        };
        let waiting = waiting_origin(&run.provider, run.channel, &self.evidence_ref());
        let channel = super::input_result::OriginChannel {
            channel_id: run.channel,
            provider: run.provider.clone(),
        };
        let running = super::input_result::running_delegation(
            &channel,
            &self.origin_id,
            &self.evidence_ref(),
            run.message().ok_or("delegation reservation invalid")?,
        );
        if let Some(receipt) = self.committed_receipt(pool).await? {
            return Ok(Some(InputResult::Terminal(receipt)));
        }
        if let Some(running) = running? {
            return Ok(Some(running));
        }
        match waiting? {
            Some(Waiting::Accepted) => Ok(Some(InputResult::Accepted {
                channel_id: run.channel,
            })),
            Some(Waiting::Owed(owed))
                if run.message() == Some(owed.message_id)
                    && owed.origins.contains(&self.origin_id) =>
            {
                let confirmed_at = chrono::DateTime::from_timestamp_millis(owed.at_ms as i64)
                    .ok_or("owed receipt instant out of range")?;
                Ok(Some(InputResult::Terminal(OriginReceipt {
                    turn_id: run.execution.clone(),
                    channel_id: run.channel.to_string(),
                    terminal_outcome: owed.outcome.as_str().to_string(),
                    terminal_confirmed_at: confirmed_at,
                })))
            }
            Some(Waiting::Owed(_)) | None => Ok(None),
        }
    }
}

pub(super) async fn read_route(
    pool: &PgPool,
    reference: &str,
) -> Result<Option<CallerRoute>, sqlx::Error> {
    let row: Option<sqlx::types::Json<CallerRoute>> =
        sqlx::query_scalar("SELECT value::JSONB FROM kv_meta WHERE key = $1")
            .bind(reference)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|row| row.0))
}

pub struct DelegationLiveEvidence<'a> {
    pub position: (&'a str, u64, u64, u64),
    pub origin_ids: &'a [String],
    pub turn_nonce: &'a str,
    pub generation: u64,
}

pub async fn observe_running(
    pool: &PgPool,
    evidence: DelegationLiveEvidence<'_>,
) -> Result<(), sqlx::Error> {
    let Some(reference) = evidence
        .origin_ids
        .iter()
        .find(|origin| is_receipt_reference(origin))
    else {
        return Ok(());
    };
    if evidence.turn_nonce.is_empty() {
        return Ok(());
    }
    let Some(route) = read_route(pool, reference)
        .await?
        .filter(|route| route.matches_live(evidence.position, evidence.origin_ids))
    else {
        return Ok(());
    };
    let Some(run) = &route.run else {
        return Ok(());
    };
    let incarnation = DelegationIncarnation {
        owner: crate::services::cluster::node_registry::resolve_self_instance_id_without_config(),
        generation: evidence.generation,
        turn_nonce: evidence.turn_nonce.to_owned(),
    };
    sqlx::query(
        "UPDATE kv_meta SET value = jsonb_set(value::jsonb, '{run,incarnation}', $2::jsonb)::text
          WHERE key = $1 AND value::jsonb#>>'{run,execution}' = $3
            AND value::jsonb#>>'{run,incarnation}' IS NULL",
    )
    .bind(reference)
    .bind(sqlx::types::Json(incarnation))
    .bind(&run.execution)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn lookup_by_origin(
    pool: &PgPool,
    worker: &str,
    origin: &str,
) -> Result<Option<Option<InputResult>>, String> {
    let Some(route) = read_route(pool, &receipt_reference(origin))
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    if route.origin_id != origin || route.worker_agent != worker {
        return Ok(Some(None));
    }
    route.input_result(pool).await.map(Some)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    Status,
    Stop,
}

impl Click {
    pub fn custom_id(self, origin: &DelegationOrigin) -> String {
        let tag = match self {
            Self::Status => STATUS_TAG,
            Self::Stop => "dlg-stop",
        };
        let id = origin
            .caller_id
            .as_deref()
            .map_or_else(|| origin.id(), receipt_reference);
        format!("{tag}|{id}")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CardOrigin {
    Minted(DelegationOrigin),
    Reference(String),
}

impl CardOrigin {
    pub async fn resolve(self, pool: Option<&PgPool>) -> Result<DelegationOrigin, String> {
        match self {
            Self::Minted(origin) => Ok(origin),
            Self::Reference(reference) => {
                let pool = pool.ok_or("delegation route unavailable")?;
                let route: Option<sqlx::types::Json<CallerRoute>> =
                    sqlx::query_scalar("SELECT value::JSONB FROM kv_meta WHERE key = $1")
                        .bind(reference)
                        .fetch_optional(pool)
                        .await
                        .map_err(|_| "delegation route unavailable")?;
                route
                    .map(|route| route.0.origin())
                    .ok_or("delegation route missing".into())
            }
        }
    }
}

/// The one check every card click passes before any lookup.
pub fn parse_click(custom_id: &str) -> Option<(Click, CardOrigin)> {
    if custom_id.len() > CUSTOM_ID_MAX {
        return None;
    }
    let (tag, origin) = custom_id.split_once('|')?;
    let click = match tag {
        STATUS_TAG => Click::Status,
        "dlg-stop" => Click::Stop,
        _ => return None,
    };
    let origin = if is_receipt_reference(origin) {
        CardOrigin::Reference(origin.to_string())
    } else {
        CardOrigin::Minted(DelegationOrigin::parse(origin)?)
    };
    Some((click, origin))
}

/// Who pressed a card control and where.
pub struct Actor {
    owner: Option<u64>,
    user: u64,
    channel: u64,
}

impl Actor {
    pub fn owns_channel(&self) -> bool {
        self.owner == Some(self.user)
    }

    /// Resolves the owner from the exact channel where the interaction occurred.
    pub fn for_card_click(
        config: Option<&Config>,
        bot_owner: Option<u64>,
        user: u64,
        channel: ChannelId,
    ) -> Self {
        let owner = config
            .and_then(|config| find_channel_binding(config, channel, None))
            .and_then(|(_, _, binding)| match binding {
                AgentChannel::Detailed(binding) => binding.owner_id,
                AgentChannel::Legacy(_) => None,
            })
            .or(bot_owner);
        Self {
            owner,
            user,
            channel: channel.get(),
        }
    }
}

/// The existing APIs a card control calls: input-result to read, the channel turn cancel to stop.
#[async_trait::async_trait]
pub trait DelegationControl {
    async fn input_result(&self, agent_id: &str, origin_id: &str) -> Result<Value, String>;
    async fn stop(&self, agent: &str, origin: &str, execution: &str) -> Result<Value, String>;
}

pub async fn click_reply(
    control: &impl DelegationControl,
    click: Click,
    origin: &DelegationOrigin,
    actor: &Actor,
    execution: &str,
) -> String {
    if actor.channel != origin.requester_channel || !actor.owns_channel() {
        return "이 채널의 소유자만 위임 카드를 조작할 수 있습니다.".to_string();
    }
    let id = origin.id();
    let state = match control.input_result(&origin.worker_agent, &id).await {
        Ok(state) => state,
        Err(error) => return format!("위임 상태를 읽지 못했습니다: {error}"),
    };
    let line = status_line(&state);
    if click == Click::Status {
        return line;
    }
    let may_stop = state["terminal"].is_null()
        && (state["consumption"] == "accepted"
            || (state["consumption"] == "consumed"
                && state["execution_id"].as_str() == Some(execution)));
    if !may_stop {
        return format!("중단할 실행이 없습니다.\n{line}");
    }
    match control.stop(&origin.worker_agent, &id, execution).await {
        Ok(answer)
            if answer["ok"] == true
                && answer["execution_id"].as_str() == Some(execution)
                && matches!(
                    answer["status"].as_str(),
                    Some("stopping" | "withdrawal_requested")
                ) =>
        {
            format!("⏹ 중단을 요청했습니다.\n{line}")
        }
        Ok(_) => format!("중단 요청이 확인되지 않았습니다.\n{line}"),
        Err(error) => format!("중단 요청이 받아들여지지 않았습니다: {error}\n{line}"),
    }
}

fn outcome_label(outcome: &str) -> &str {
    match outcome {
        "completed" => "✅ 완료",
        "cancelled" => "⏹ 중단됨",
        "failed" => "❌ 실패",
        "empty" => "∅ 빈 응답",
        other => other,
    }
}

fn status_line(state: &Value) -> String {
    let channel = state["channel_id"].as_str().unwrap_or("?");
    match (state["consumption"].as_str(), &state["terminal"]) {
        (Some("accepted"), _) => format!("⏳ 대기 중 — 아직 시작 전입니다 · <#{channel}>"),
        (Some("consumed"), Value::Null) => format!("▶️ 실행 중 · <#{channel}>"),
        (Some("consumed"), terminal) => {
            let outcome = terminal["outcome"].as_str().unwrap_or("?");
            let at = terminal["confirmed_at"].as_str().unwrap_or("?");
            format!("{} · {at} · <#{channel}>", outcome_label(outcome))
        }
        _ => "상태를 알 수 없습니다.".to_string(),
    }
}

fn result_card(
    route: &CallerRoute,
    receipt: &OriginReceipt,
    result: &WorkerResultProjection,
) -> String {
    let origin = route.origin();
    let outcome = outcome_label(&receipt.terminal_outcome);
    let answer = result
        .answer
        .as_ref()
        .map(|answer| answer.text.replace('@', "＠"));
    let body = match answer {
        Some(text) if text.chars().count() > ANSWER_PREVIEW_CHARS => {
            let cut: String = text.chars().take(ANSWER_PREVIEW_CHARS).collect();
            format!(
                "{cut}…\n전체 답은 워커 채널 <#{}>에 있습니다.",
                receipt.channel_id
            )
        }
        Some(text) => text,
        None => format!("결과는 워커 채널 <#{}>에서 확인하세요.", receipt.channel_id),
    };
    let status = match result.worker_result.status() {
        WorkerStatus::Success => "성공",
        WorkerStatus::Partial => "부분 완료",
        WorkerStatus::Failed => "실패",
        WorkerStatus::Cancelled => "중단",
        WorkerStatus::Blocked => "보류",
        WorkerStatus::Unreported => "미보고",
    };
    let summary = result
        .worker_result
        .summary()
        .map(|text| {
            let text: String = text
                .chars()
                .take(120)
                .collect::<String>()
                .replace('@', "＠");
            format!(" · {text}")
        })
        .unwrap_or_default();
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    let rendered = format!(
        "📬 **위임 결과** · `{worker}` · {outcome}\n업무 결과: {status}{summary}\n{body}\n-# origin `{id}`"
    );
    adk_runtime::services::discord::tui_task_card::clamp_discord_message_content(&rendered)
}

pub fn accept_content(route: &CallerRoute) -> Option<String> {
    let channel = route.run.as_ref()?.channel;
    let origin = route.origin();
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    Some(format!(
        "📨 **위임 접수** · `{worker}` → <#{channel}>\n-# origin `{id}`"
    ))
}

type CardRow = (String, Option<String>, Option<String>);

async fn find_accept_card(pool: &PgPool, origin: &str) -> Result<Option<CardRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT status, transport_state, transport_message_id FROM message_outbox
         WHERE session_key = $1 AND source = $2 AND reason_code = $3 ORDER BY id LIMIT 1",
    )
    .bind(origin)
    .bind(crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE)
    .bind(ACCEPT_REASON)
    .fetch_optional(pool)
    .await
}

pub async fn stage_accept_response(pool: &PgPool, origin: &str) -> Result<Value, String> {
    let Some(route) = stored_delegation(pool, origin).await? else {
        return Err("delegation_route_unavailable".to_owned());
    };
    if find_accept_card(pool, origin)
        .await
        .map_err(|error| error.to_string())?
        .is_none()
    {
        stage_accept_card(pool, &route).await?;
    }
    let (state, message) = match find_accept_card(pool, origin)
        .await
        .map_err(|error| error.to_string())?
    {
        Some((status, transport, message)) => {
            let state = match (status.as_str(), transport.as_deref()) {
                ("sent", Some("acked")) => "sent",
                (_, Some("unknown")) => "unknown",
                ("failed" | "cancelled", _) => "failed",
                _ => "queued",
            };
            (state, message)
        }
        None => return Err("delegation_admission_unconfirmed".to_owned()),
    };
    let mut response = serde_json::json!({"state": state, "message_id": message});
    if state == "failed" {
        response["error"] = Value::String("delegation_accept_send_failed".into());
    }
    Ok(response)
}

pub async fn stored_delegation(pool: &PgPool, origin: &str) -> Result<Option<CallerRoute>, String> {
    Ok(read_route(pool, &receipt_reference(origin))
        .await
        .map_err(|error| error.to_string())?
        .filter(|route| route.origin_id == origin && route.run.is_some()))
}

async fn stage_accept_card(pool: &PgPool, route: &CallerRoute) -> Result<bool, String> {
    if route.run.as_ref().is_none_or(|run| {
        run.reserved_at
            < chrono::Utc::now() - chrono::Duration::hours(i64::from(PUBLISH_WINDOW_HOURS))
    }) {
        return Ok(false);
    }
    let Some(status) = route.admitted(pool).await? else {
        return Ok(false);
    };
    route
        .accept(pool, status)
        .await
        .map_err(|error| error.to_string())?;
    let Some(content) = accept_content(route) else {
        return Ok(false);
    };
    stage_card(
        pool,
        route,
        &content,
        &route.requester_provider,
        (ACCEPT_REASON, ACCEPT_DEDUPE_PREFIX),
    )
    .await?;
    Ok(true)
}

async fn stage_card(
    pool: &PgPool,
    route: &CallerRoute,
    content: &str,
    bot: &str,
    (reason, prefix): (&str, &str),
) -> Result<(), String> {
    let target = format!("channel:{}", route.requester_channel);
    let dedupe = format!("{prefix}{}", route.origin_id);
    let message = OutboxMessage {
        target: &target,
        content,
        bot,
        source: crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE,
        reason_code: Some(reason),
        session_key: Some(&route.origin_id),
    };
    crate::services::message_outbox::enqueue_delegation_card(
        pool,
        &route.origin_id,
        message,
        &dedupe,
    )
    .await
    .map_err(|error| format!("stage delegation card failed: {error:?}"))?;
    Ok(())
}

pub async fn verified_accept_message(
    pool: &PgPool,
    route: &CallerRoute,
    channel: u64,
    message_id: u64,
) -> Result<bool, String> {
    let key = format!("{ACCEPT_DEDUPE_PREFIX}{}", route.origin_id);
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM message_outbox
          WHERE dedupe_key=$1 AND target=$2 AND bot=$3 AND session_key=$4
            AND source=$5 AND reason_code=$6 AND transport_state='acked'
            AND status='sent' AND transport_message_id=$7)",
    )
    .bind(key)
    .bind(format!("channel:{channel}"))
    .bind(&route.requester_provider)
    .bind(&route.origin_id)
    .bind(crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE)
    .bind(ACCEPT_REASON)
    .bind(message_id.to_string())
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())
}

pub async fn publish_result_cards(pool: &PgPool) -> Result<usize, String> {
    reconcile_cards(pool, &mut None).await
}

async fn reconcile_cards(
    pool: &PgPool,
    accept_cursor: &mut Option<String>,
) -> Result<usize, String> {
    let acceptance = sqlx::query_as::<_, (String, sqlx::types::Json<CallerRoute>)>(
        "WITH routes AS MATERIALIZED (
           SELECT key, value::jsonb AS route FROM kv_meta WHERE starts_with(key, $1)
         )
         SELECT key, route FROM routes
          WHERE route#>>'{run,execution}' IS NOT NULL
            AND (route#>>'{run,reserved_at}')::timestamptz >= NOW() - make_interval(hours => $2)
            AND NOT EXISTS (SELECT 1 FROM message_outbox WHERE session_key = (route->>'origin_id')
                 AND source = $3 AND reason_code = $4)
            AND ($5::text IS NULL OR key > $5)
          ORDER BY key LIMIT $6",
    )
    .bind(REFERENCE_PREFIX)
    .bind(PUBLISH_WINDOW_HOURS)
    .bind(crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE)
    .bind(ACCEPT_REASON)
    .bind(accept_cursor.as_deref())
    .bind(PUBLISH_BATCH)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    *accept_cursor = acceptance.last().map(|(key, _)| key.clone());
    for (_, sqlx::types::Json(route)) in acceptance {
        if let Err(error) = stage_accept_card(pool, &route).await {
            tracing::warn!(%error, "delegation acceptance remains unstaged");
        }
    }

    let due = sqlx::query_scalar::<_, sqlx::types::Json<CallerRoute>>(
        "WITH routes AS MATERIALIZED (
           SELECT key, value::jsonb AS route FROM kv_meta WHERE starts_with(key, $1)
         )
         SELECT route FROM routes r
          WHERE route#>>'{run,execution}' IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM message_outbox WHERE session_key = (route->>'origin_id')
                 AND source = $3 AND reason_code = $5)
            AND EXISTS (
              SELECT 1 FROM turns t
              WHERE t.turn_id = r.route#>>'{run,execution}'
                AND t.channel_id = r.route#>>'{run,channel}' AND t.provider = r.route#>>'{run,provider}'
                AND (t.agent_id IS NULL OR t.agent_id = r.route->>'worker_agent')
                AND t.consumed_origin_ids @> ARRAY[r.key, r.route->>'origin_id']
                AND t.terminal_outcome IS NOT NULL
                AND t.terminal_confirmed_at >= NOW() - make_interval(hours => $2)
              UNION ALL
              SELECT 1 FROM turns_archive t
              WHERE t.turn_id = r.route#>>'{run,execution}'
                AND t.channel_id = r.route#>>'{run,channel}' AND t.provider = r.route#>>'{run,provider}'
                AND (t.agent_id IS NULL OR t.agent_id = r.route->>'worker_agent')
                AND t.consumed_origin_ids @> ARRAY[r.key, r.route->>'origin_id']
                AND t.terminal_outcome IS NOT NULL
                AND t.terminal_confirmed_at >= NOW() - make_interval(hours => $2)
            )
          ORDER BY route#>>'{run,reserved_at}'
          LIMIT $4",
    )
    .bind(REFERENCE_PREFIX)
    .bind(PUBLISH_WINDOW_HOURS)
    .bind(crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE)
    .bind(PUBLISH_BATCH)
    .bind(RESULT_REASON)
    .fetch_all(pool).await.map_err(|error| error.to_string())?;
    let mut staged = 0;
    for sqlx::types::Json(route) in due {
        let Some(receipt) = route.committed_receipt(pool).await? else {
            continue;
        };
        let result = project_worker_result(pool, &receipt).await?;
        if result.answer_state == AnswerState::Pending {
            continue;
        }
        stage_accept_card(pool, &route).await?;
        let content = result_card(&route, &receipt, &result);
        stage_card(
            pool,
            &route,
            &content,
            "notify",
            (RESULT_REASON, RESULT_DEDUPE_PREFIX),
        )
        .await?;
        staged += 1;
    }
    Ok(staged)
}

/// Leader loop: stages due result cards, at once on boot and then every few seconds.
pub async fn result_card_loop(pool: PgPool) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut accept_cursor = None;
    loop {
        tick.tick().await;
        if let Err(error) = reconcile_cards(&pool, &mut accept_cursor).await {
            tracing::warn!(%error, "delegation result cards not staged");
        }
    }
}

#[cfg(test)]
#[path = "delegation_tests.rs"]
mod tests;

//! A delegation: a handoff whose origin names the requesting channel, with `[상태]`/`[중단]` controls
//! and one result card per ended run its records back; `/message` reports are not checked.

use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};

use super::input_result::{
    final_answer, start_metadata_with_delegation, start_metadata_with_origin,
};
use super::origin_metadata::{
    ORIGIN_PREFIX, REFERENCE_FIELD, REFERENCE_PREFIX, is_receipt_reference,
    metadata_receipt_origins,
};
use crate::config::{AgentChannel, Config};
use crate::db::turns::OriginReceipt;
use crate::domain::outbound::outbox::OutboxMessage;
use crate::services::channel_roles::config_projection::find_channel_binding;
use crate::services::provider::ProviderKind;

pub mod thread_worker;

const NONCE_LEN: usize = 16;
/// Discord rejects a component whose custom_id is longer.
const CUSTOM_ID_MAX: usize = 100;
const STATUS_TAG: &str = "dlg-status";
const MAX_ORIGIN_LEN: i32 = (CUSTOM_ID_MAX - STATUS_TAG.len() - 1) as i32;
const RESULT_ORIGIN_PATTERN: &str = r"^dlg:[1-9][0-9]{0,19}:[0-9a-f]{16}:[A-Za-z0-9_.-]+$";
const RESULT_DEDUPE_PREFIX: &str = "delegation-result:";
/// Receipts older than this are left alone. It stays inside outbox retention, so a card that was
/// sent and later pruned is never posted again.
const PUBLISH_WINDOW_HOURS: i32 = 24;
const PUBLISH_BATCH: i64 = 32;
/// The channel recorded before a delegation starts, so result checks use the execution's channel.
const TARGET_AUDIT_TYPE: &str = "delegation_target";
const TARGET_PREFIX: &str = "channel=";
/// Where a result whose origin does not match the delegation records is kept instead of posted.
const WITHHELD_AUDIT_TYPE: &str = "delegation_result";
const WITHHELD_AUDIT_ACTOR: &str = "delegation-result-publisher";
const ANSWER_PREVIEW_CHARS: usize = 1500;

/// The public input ID and the route needed by the requesting channel's card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationOrigin {
    pub requester_channel: u64,
    pub worker_agent: String,
    nonce: String,
    caller_id: Option<String>,
    worker_channel: Option<u64>,
}

impl DelegationOrigin {
    fn new(requester_channel: u64, worker_agent: &str) -> Result<Self, &'static str> {
        let nonce = uuid::Uuid::new_v4().simple().to_string()[..NONCE_LEN].to_string();
        let worker_agent = worker_agent.trim().to_string();
        let origin = Self {
            requester_channel,
            worker_agent,
            nonce,
            caller_id: None,
            worker_channel: None,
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
        self.id().replace('`', "＇").replace(['\r', '\n'], " ")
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
            worker_channel: None,
        })
    }
}

/// A delegation handoff: its origin and the provider whose bot runs the requesting channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegation {
    pub origin: DelegationOrigin,
    pub requester_provider: ProviderKind,
}

#[derive(Deserialize, Serialize)]
struct CallerRoute {
    origin_id: String,
    requester_agent: String,
    requester_channel: u64,
    requester_provider: String,
    worker_agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_worker: Option<thread_worker::ThreadWorker>,
}

impl CallerRoute {
    fn origin(&self) -> DelegationOrigin {
        DelegationOrigin {
            requester_channel: self.requester_channel,
            worker_agent: self.worker_agent.clone(),
            nonce: String::new(),
            caller_id: Some(self.origin_id.clone()),
            worker_channel: thread_worker::child_of(self),
        }
    }

    async fn bind(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        reference: &str,
    ) -> Result<Option<Self>, sqlx::Error> {
        let row: Option<sqlx::types::Json<Self>> = sqlx::query_scalar(
            "INSERT INTO kv_meta (key, value) VALUES ($1, $2::JSONB::TEXT)
             ON CONFLICT (key) DO UPDATE SET value = kv_meta.value
              WHERE kv_meta.value::JSONB->>'origin_id' = $2::JSONB->>'origin_id'
                AND kv_meta.value::JSONB->>'requester_agent' = $2::JSONB->>'requester_agent'
                AND kv_meta.value::JSONB->>'worker_agent' = $2::JSONB->>'worker_agent'
                AND NOT (kv_meta.value::JSONB ? 'thread_worker')
             RETURNING value::JSONB",
        )
        .bind(reference)
        .bind(sqlx::types::Json(self))
        .fetch_optional(&mut **tx)
        .await?;
        Ok(row.map(|row| row.0))
    }
}

async fn caller_route(pool: &PgPool, reference: &str) -> Result<Option<CallerRoute>, sqlx::Error> {
    let row: Option<sqlx::types::Json<CallerRoute>> =
        sqlx::query_scalar("SELECT value::JSONB FROM kv_meta WHERE key = $1")
            .bind(reference)
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|row| row.0))
}

fn caller_metadata(metadata: Option<Value>, id: &str) -> Result<(Value, String), &'static str> {
    let mut metadata =
        start_metadata_with_origin(metadata, Some(id))?.ok_or("metadata_not_object")?;
    let reference = receipt_reference(id);
    metadata[REFERENCE_FIELD] = Value::String(reference.clone());
    Ok((metadata, reference))
}

fn receipt_reference(origin_id: &str) -> String {
    [REFERENCE_PREFIX, &hex::encode(Sha256::digest(origin_id))].concat()
}

fn valid_worker(agent: &str) -> bool {
    !agent.is_empty()
        && agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

#[derive(Debug)]
pub struct HandoffOrigin {
    pub requester_bindings: Option<crate::db::agents::AgentChannelBindings>,
    pub metadata: Option<Value>,
    pub delegation: Option<Delegation>,
    pub route: Option<Transaction<'static, Postgres>>,
}

/// Keeps the caller's route provisional until admission. The unique key serializes contenders.
pub async fn handoff_origin(
    pool: &PgPool,
    from_agent_id: &str,
    to_agent_id: &str,
    delegation: bool,
    origin_id: Option<&str>,
    metadata: Option<Value>,
) -> Result<HandoffOrigin, (u16, &'static str)> {
    if !delegation {
        let metadata = start_metadata_with_origin(metadata, origin_id).map_err(|e| (400, e))?;
        return Ok(HandoffOrigin {
            requester_bindings: None,
            metadata,
            delegation: None,
            route: None,
        });
    }
    let caller_id = origin_id.map(|id| id.trim()).filter(|id| !id.is_empty());
    let from_agent_id = from_agent_id.trim();
    let to_agent_id = to_agent_id.trim();
    let unavailable = (503, "delegation_requester_unavailable");
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, from_agent_id)
        .await
        .map_err(|_| unavailable)?
        .ok_or((404, "delegation_requester_not_found"))?;
    let channel = bindings.primary_channel().and_then(|channel| {
        crate::config::resolve_channel_alias(&channel)
            .or_else(|| channel.parse::<u64>().ok())
            .filter(|id| *id > 0)
    });
    let (Some(channel), Some(requester_provider)) =
        (channel, bindings.resolved_primary_provider_kind())
    else {
        return Err((422, "delegation_requester_has_no_channel"));
    };
    if let Some(id) = caller_id {
        let (metadata, reference) = caller_metadata(metadata, id).map_err(|error| (400, error))?;
        if id.contains('\0') {
            return Err((400, "origin_id_invalid"));
        }
        if !valid_worker(to_agent_id) {
            return Err((400, "delegation_worker_id_unsupported"));
        }
        let mut route_tx = pool.begin().await.map_err(|_| unavailable)?;
        let route = CallerRoute {
            origin_id: id.to_string(),
            requester_agent: from_agent_id.to_string(),
            requester_channel: channel,
            requester_provider: requester_provider.as_str().to_string(),
            worker_agent: to_agent_id.to_string(),
            thread_worker: None,
        }
        .bind(&mut route_tx, &reference)
        .await
        .map_err(|_| unavailable)?
        .ok_or((400, "origin_id_conflict"))?;
        return Ok(HandoffOrigin {
            requester_bindings: Some(bindings),
            metadata: Some(metadata),
            delegation: Some(Delegation {
                origin: route.origin(),
                requester_provider: ProviderKind::from_str_or_unsupported(
                    &route.requester_provider,
                ),
            }),
            route: Some(route_tx),
        });
    }
    let origin = DelegationOrigin::new(channel, to_agent_id).map_err(|e| (400, e))?;
    let metadata = start_metadata_with_delegation(metadata, &origin).map_err(|e| (400, e))?;
    let delegation = Delegation {
        origin,
        requester_provider,
    };
    Ok(HandoffOrigin {
        requester_bindings: Some(bindings),
        metadata,
        delegation: Some(delegation),
        route: None,
    })
}

/// Records the start channel for a delegation. A caller route and its target commit together.
pub async fn record_target(
    pool: &PgPool,
    metadata: Option<&Value>,
    channel: u64,
    parent_turn_id: Option<&str>,
    route: Option<&mut Transaction<'_, Postgres>>,
) -> Result<(), String> {
    let origin = metadata_receipt_origins(metadata).find(|origin| {
        if route.is_some() {
            is_receipt_reference(origin)
        } else {
            DelegationOrigin::parse(origin).is_some()
        }
    });
    let Some(origin) = origin else {
        return Ok(());
    };
    let detail = parent_turn_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
        .map(|id| serde_json::json!({"parent_turn_id": id}));
    let insert = sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(origin)
    .bind(format!("{TARGET_PREFIX}{channel}"))
    .bind("agent-handoff")
    .bind(detail);
    match route {
        Some(tx) => insert.execute(&mut **tx).await,
        None => insert.execute(pool).await,
    }
    .map(|_| ())
    .map_err(|error| format!("record delegation target failed: {error}"))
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
                caller_route(pool, &reference)
                    .await
                    .map_err(|_| "delegation route unavailable")?
                    .map(|route| route.origin())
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
    /// A non-forced cancel of the turn on `channel_id`; each host stops its own way, queue kept.
    async fn stop(&self, channel_id: &str) -> Result<Value, String>;
}

/// Only the owner pressing in the requesting channel may read or stop; a stop goes out only while
/// input-result names a running execution, and only to the channel that execution runs on.
pub async fn click_reply(
    control: &(dyn DelegationControl + Sync),
    click: Click,
    origin: &DelegationOrigin,
    actor: &Actor,
) -> String {
    if actor.owner != Some(actor.user) || actor.channel != origin.requester_channel {
        return "이 위임 카드는 비서 채널 소유자만 이 채널에서 조작할 수 있습니다.".to_string();
    }
    let state = match control
        .input_result(&origin.worker_agent, &origin.id())
        .await
    {
        Ok(state) => state,
        Err(error) if click == Click::Stop => {
            return format!("상태를 읽지 못해 중단하지 않았습니다: {error}");
        }
        Err(error) => return format!("상태를 읽지 못했습니다: {error}"),
    };
    if origin.worker_channel.is_some_and(|channel| {
        state["channel_id"]
            .as_str()
            .and_then(|value| value.parse().ok())
            != Some(channel)
    }) {
        return "위임 스레드의 실행을 확인하지 못했습니다.".into();
    }
    let line = status_line(&state);
    let running = state["consumption"] == "consumed" && state["terminal"].is_null();
    let channel = state["channel_id"]
        .as_str()
        .filter(|id| running && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
    match (click, channel) {
        (Click::Status, _) => line,
        (Click::Stop, Some(channel)) => match control.stop(channel).await {
            // A Herdr holder that refused its `/stop` answers 200 with the turn still running.
            Ok(answer) if answer["turn_status"] == "refused" => {
                let reason = answer["reason"].as_str().or(answer["intent"].as_str());
                let reason = reason.unwrap_or("refused");
                format!("중단 요청이 받아들여지지 않았습니다: {reason}\n{line}")
            }
            Ok(_) => format!("⏹ 중단을 요청했습니다.\n{line}"),
            Err(error) => format!("중단 요청이 받아들여지지 않았습니다: {error}\n{line}"),
        },
        (Click::Stop, None) => format!("중단할 실행이 없습니다.\n{line}"),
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

/// The card for one ended delegation: its outcome and the verified final answer, else a pointer
/// to the worker channel.
fn result_card(origin: &DelegationOrigin, receipt: &OriginReceipt, answer: Option<&str>) -> String {
    let outcome = outcome_label(&receipt.terminal_outcome);
    let body = match answer {
        Some(text) if text.chars().count() > ANSWER_PREVIEW_CHARS => {
            let cut: String = text.chars().take(ANSWER_PREVIEW_CHARS).collect();
            format!(
                "{cut}…\n전체 답은 워커 채널 <#{}>에 있습니다.",
                receipt.channel_id
            )
        }
        Some(text) => text.to_string(),
        None => format!("결과는 워커 채널 <#{}>에서 확인하세요.", receipt.channel_id),
    };
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    format!("📬 **위임 결과** · `{worker}` · {outcome}\n{body}\n-# origin `{id}`")
}

/// Stages a result card for each recently ended delegation without one, from committed receipts
/// alone, so any writer or restart is covered; the origin-keyed dedupe keeps it to one.
pub async fn publish_result_cards(pool: &PgPool) -> Result<usize, String> {
    publish_result_card_batch(pool)
        .await
        .map(|(staged, _)| staged)
}

async fn publish_result_card_batch(pool: &PgPool) -> Result<(usize, usize), String> {
    // Compare padded channel strings in byte order so even malformed values need no numeric cast.
    let due: Vec<(
        String,
        String,
        Option<String>,
        String,
        chrono::DateTime<chrono::Utc>,
        String,
        Option<String>,
        Option<sqlx::types::Json<CallerRoute>>,
    )> = sqlx::query_as(
        "SELECT t.turn_id, t.channel_id, t.agent_id, t.terminal_outcome, t.terminal_confirmed_at,
                COALESCE(route.value::JSONB->>'origin_id', o.origin),
                (SELECT a.action FROM audit_logs a
                  WHERE a.entity_type = $8 AND a.entity_id = o.origin
                  ORDER BY a.id LIMIT 1), route.value::JSONB
               FROM turns t CROSS JOIN LATERAL unnest(t.consumed_origin_ids) AS o(origin)
               LEFT JOIN kv_meta route ON route.key = o.origin AND starts_with(o.origin, $9)
              WHERE t.finished_at >= NOW() - make_interval(hours => $1)
                AND t.terminal_outcome IS NOT NULL AND t.terminal_confirmed_at IS NOT NULL
                AND (t.consumed_origin_ids @> ARRAY[route.value::JSONB->>'origin_id']
                     OR (o.origin COLLATE \"C\" ~ $4
                         AND lpad(split_part(o.origin, ':', 2), 20, '0') COLLATE \"C\" <= $5
                         AND octet_length(o.origin) <= $6))
                AND NOT EXISTS (SELECT 1 FROM message_outbox m
                                WHERE m.dedupe_key = $2 || COALESCE(route.value::JSONB->>'origin_id', o.origin))
                AND NOT EXISTS (SELECT 1 FROM audit_logs a
                                 WHERE a.entity_type = $7
                                   AND a.entity_id = COALESCE(route.value::JSONB->>'origin_id', o.origin)
                                   AND right(a.action, length(t.turn_id) + 7)
                                       = '(turn ' || t.turn_id || ')')
              ORDER BY t.finished_at, t.turn_id LIMIT $3",
    )
    .bind(PUBLISH_WINDOW_HOURS)
    .bind(RESULT_DEDUPE_PREFIX)
    .bind(PUBLISH_BATCH)
    .bind(RESULT_ORIGIN_PATTERN)
    .bind(u64::MAX.to_string())
    .bind(MAX_ORIGIN_LEN)
    .bind(WITHHELD_AUDIT_TYPE)
    .bind(TARGET_AUDIT_TYPE)
    .bind(REFERENCE_PREFIX)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("read ended delegations failed: {error}"))?;
    let mut staged = 0;
    let mut withheld = 0;
    for (
        turn_id,
        channel_id,
        agent_id,
        terminal_outcome,
        terminal_confirmed_at,
        origin_id,
        target,
        route,
    ) in due
    {
        let thread_route = route.as_ref().and_then(|route| {
            route
                .0
                .thread_worker
                .as_ref()
                .map(|_| thread_worker::child_of(&route.0))
        });
        let origin = route
            .map(|route| route.0.origin())
            .or_else(|| DelegationOrigin::parse(&origin_id));
        let Some(origin) = origin else {
            continue;
        };
        let agent = agent_id.as_deref().map(str::trim).filter(|a| !a.is_empty());
        let target = target.as_deref().and_then(recorded_target);
        let wrong_thread = thread_route.is_some_and(|child| {
            child.is_none() || child != target || channel_id.parse::<u64>().ok() != child
        });
        let mismatch = if wrong_thread {
            Some("worker_did_not_run_in_its_thread")
        } else {
            origin_mismatch(&origin, agent, &channel_id, target)
        };
        if let Some(reason) = mismatch {
            withhold_result(pool, &origin_id, &turn_id, reason).await?;
            withheld += 1;
            continue;
        }
        let receipt = OriginReceipt {
            turn_id,
            channel_id,
            terminal_outcome,
            terminal_confirmed_at,
        };
        let answer = final_answer(pool, &receipt).await?;
        let content = result_card(&origin, &receipt, answer.as_ref().map(|a| a.text.as_str()));
        let target = format!("channel:{}", origin.requester_channel);
        let message = OutboxMessage {
            target: &target,
            content: &content,
            bot: "notify",
            source: crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE,
            reason_code: Some("delegation.result"),
            session_key: Some(&origin_id),
        };
        let dedupe = format!("{RESULT_DEDUPE_PREFIX}{origin_id}");
        crate::services::message_outbox::enqueue_outbox_pg_with_exact_origin(
            pool, message, &dedupe, None, None, None, None,
        )
        .await
        .map_err(|error| format!("stage delegation result failed: {error:?}"))?;
        staged += 1;
    }
    Ok((staged, withheld))
}

fn recorded_target(action: &str) -> Option<u64> {
    action.strip_prefix(TARGET_PREFIX)?.parse().ok()
}

/// Why a receipt may not report for `origin`: a named agent must be the worker, an agentless one
/// must be from the recorded start channel (an unrecorded origin predates records: none to match).
fn origin_mismatch(
    origin: &DelegationOrigin,
    turn_agent: Option<&str>,
    turn_channel: &str,
    target: Option<u64>,
) -> Option<&'static str> {
    let worker_ran = match (turn_agent, target) {
        (Some(agent), _) => agent == origin.worker_agent,
        (None, Some(target)) => turn_channel.trim().parse::<u64>().ok() == Some(target),
        (None, None) => true,
    };
    (!worker_ran).then_some("worker_did_not_run_it")
}

/// Keeps an unverified report as a record only: no card, so no channel sees or wakes on it. The
/// record skips only this execution, so the worker's own receipt for the origin still reports.
async fn withhold_result(
    pool: &PgPool,
    origin_id: &str,
    turn_id: &str,
    reason: &str,
) -> Result<(), String> {
    tracing::warn!(origin_id, turn_id, reason, "delegation result withheld");
    sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor) VALUES ($1, $2, $3, $4)",
    )
    .bind(WITHHELD_AUDIT_TYPE)
    .bind(origin_id)
    .bind(format!("result_withheld: {reason} (turn {turn_id})"))
    .bind(WITHHELD_AUDIT_ACTOR)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| format!("record withheld delegation result failed: {error}"))
}

pub async fn result_card_loop_with_wakeup(
    pool: PgPool,
    wakeups: impl futures::Stream<Item = ()> + Send,
    fallback: std::time::Duration,
) {
    use futures::StreamExt;

    let wakeups = wakeups.fuse();
    tokio::pin!(wakeups);
    loop {
        let delay = match publish_result_card_batch(&pool).await {
            Ok((staged, withheld)) if staged + withheld >= PUBLISH_BATCH as usize => continue,
            Ok(_) => fallback,
            Err(error) => {
                tracing::warn!(%error, "delegation result cards not staged");
                fallback.min(std::time::Duration::from_secs(5))
            }
        };
        tokio::select! {
            Some(()) = wakeups.next() => {}
            () = tokio::time::sleep(delay) => {}
        }
    }
}

#[cfg(test)]
#[path = "delegation_tests.rs"]
mod tests;

use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};

use super::input_result::{
    AnswerAbsenceReason, DelegatedChannel, InputResult, TerminalDetails, lookup, origin_channels,
    resolve_channel, start_metadata_with_delegation, start_metadata_with_origin, terminal_details,
};
use super::origin_metadata::{
    ORIGIN_PREFIX, REFERENCE_FIELD, REFERENCE_PREFIX, is_receipt_reference,
    metadata_receipt_origins,
};
use crate::config::Config;
use crate::db::turns::OriginReceipt;
use crate::domain::bot_role::UtilityBotRole;
use crate::domain::outbound::outbox::OutboxMessage;
use crate::services::channel_roles::config_projection::find_channel_binding;
use crate::services::provider::ProviderKind;

pub mod thread_worker;

const NONCE_LEN: usize = 16;
const CUSTOM_ID_MAX: usize = 100;
const STATUS_TAG: &str = "dlg-status";
const MAX_ORIGIN_LEN: i32 = (CUSTOM_ID_MAX - STATUS_TAG.len() - 1) as i32;
const RESULT_ORIGIN_PATTERN: &str = r"^dlg:[1-9][0-9]{0,19}:[0-9a-f]{16}:[A-Za-z0-9_.-]+$";
const RESULT_DEDUPE_PREFIX: &str = "delegation-result:";
const PUBLISH_WINDOW_HOURS: i32 = 24;
const PUBLISH_BATCH: i64 = 32;
const RECORD_GRACE: chrono::Duration = chrono::Duration::seconds(120);
const RECHECK_DELAY: std::time::Duration = std::time::Duration::from_secs(5);
const LISTED_DAYS: i32 = 7;
const TARGET_AUDIT_TYPE: &str = "delegation_target";
const TARGET_PREFIX: &str = "channel=";
const WITHHELD_AUDIT_TYPE: &str = "delegation_result";
const WITHHELD_AUDIT_ACTOR: &str = "delegation-result-publisher";
const ANSWER_PREVIEW_CHARS: usize = 1500;
const ATTEMPTED_METHODS_SHOWN: usize = 3;
const TITLE_CHARS: usize = 40;
const CHECK_DEDUPE_PREFIX: &str = "delegation-check:";
const SUPERSEDE_DEDUPE_PREFIX: &str = "delegation-supersede-refused:";
const WAKE_AUDIT_TYPE: &str = "delegation_wake";
const WOKEN: &str = "woken";
const REPORT_WAKE_PREFIX: &str = "dlg-wake:";
const CHECK_WAKE_PREFIX: &str = "dlg-stale:";
const WAKE_START_CAP: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportBy {
    #[default]
    ServerCard,
    Secretary,
    WorkerDirect,
}

impl ReportBy {
    fn body_owner(self, details: &TerminalDetails) -> Self {
        match self {
            Self::WorkerDirect if details.status != "success" => Self::ServerCard,
            chosen => chosen,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct DelegationTerms {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_user: Option<String>,
    #[serde(default)]
    pub report_by: ReportBy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_parent: Option<u64>,
}

impl DelegationTerms {
    pub fn from_request(
        delegation: bool,
        requester_agent: &str,
        report_by: Option<ReportBy>,
        next_check_at: Option<&str>,
        supersedes: Option<&str>,
    ) -> Result<Self, &'static str> {
        if !delegation {
            let asked = report_by.is_some() || next_check_at.is_some() || supersedes.is_some();
            return if asked {
                Err("delegation_required")
            } else {
                Ok(Self::default())
            };
        }
        let next_check_at_ms = next_check_at
            .map(|at| {
                chrono::DateTime::parse_from_rfc3339(at.trim())
                    .ok()
                    .filter(|at| *at > chrono::Utc::now())
                    .map(|at| at.timestamp_millis())
                    .ok_or("next_check_at_invalid")
            })
            .transpose()?;
        Ok(Self {
            parent_turn_id: None,
            requester_agent: Some(requester_agent.trim().to_string()),
            requester_user: None,
            report_by: report_by.unwrap_or_default(),
            next_check_at_ms,
            thread_parent: None,
        })
    }

    pub fn expect_reply(&self, requested: Option<bool>) -> Result<Option<bool>, &'static str> {
        match (&self.requester_agent, self.report_by) {
            (None, _) => Ok(requested),
            (Some(_), ReportBy::WorkerDirect) => Ok(Some(true)),
            (Some(_), _) if requested == Some(true) => Err("expect_reply_conflicts_with_report_by"),
            (Some(_), _) => Ok(Some(false)),
        }
    }

    pub fn with_parent(mut self, parent_turn_id: Option<&str>) -> Self {
        self.parent_turn_id = parent_turn_id
            .map(str::trim)
            .filter(|id| !id.is_empty() && !id.chars().any(char::is_control))
            .map(str::to_string);
        self
    }
}

struct RecordedDelegation {
    origin: DelegationOrigin,
    requester_agent: Option<String>,
    requester_user: Option<String>,
    channel: Option<DelegatedChannel>,
}

async fn sole_agent_on(pool: &PgPool, channel: u64) -> Result<Option<String>, String> {
    let agents = crate::db::agents::load_all_agent_channel_bindings_pg(pool)
        .await
        .map_err(|error| format!("read delegation requester failed: {error}"))?;
    let mut owners = agents.into_iter().filter(|(_, bindings)| {
        let bound = bindings.all_channels();
        bound.iter().any(|id| resolve_channel(id) == Some(channel))
    });
    let owner = owners.next();
    Ok(owner.filter(|_| owners.next().is_none()).map(|(id, _)| id))
}

async fn recorded_delegation(
    pool: &PgPool,
    origin_id: &str,
) -> Result<Option<RecordedDelegation>, String> {
    type Row = (
        String,
        Option<sqlx::types::Json<DelegationTerms>>,
        Option<sqlx::types::Json<CallerRoute>>,
    );
    let row: Option<Row> = sqlx::query_as(
        "SELECT a.action, a.detail, route.value::JSONB FROM audit_logs a
           LEFT JOIN kv_meta route ON route.key = a.entity_id AND a.entity_id = $3
          WHERE a.entity_type = $1 AND a.entity_id IN ($2, $3) ORDER BY a.id LIMIT 1",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(origin_id)
    .bind(receipt_reference(origin_id))
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("read delegation target failed: {error}"))?;
    let Some((action, terms, route)) = row else {
        return Ok(None);
    };
    let route = route.map(|route| route.0);
    let minted = || DelegationOrigin::parse(origin_id);
    let Some(origin) = route.as_ref().map(CallerRoute::origin).or_else(minted) else {
        return Ok(None);
    };
    let own_thread = (terms.as_ref()).is_some_and(|terms| terms.0.thread_parent.is_some());
    let (named, requester_user) = terms
        .map(|terms| (terms.0.requester_agent, terms.0.requester_user))
        .unwrap_or_default();
    let named = route.map(|route| route.requester_agent).or(named);
    let requester_agent = match named {
        Some(agent) => Some(agent),
        None => sole_agent_on(pool, origin.requester_channel).await?,
    };
    Ok(Some(RecordedDelegation {
        origin,
        requester_agent,
        requester_user,
        channel: recorded_target(&action).map(|id| DelegatedChannel { id, own_thread }),
    }))
}

pub async fn delegated_channel(
    pool: &PgPool,
    agent_id: &str,
    origin_id: &str,
) -> Result<Option<DelegatedChannel>, String> {
    let recorded = recorded_delegation(pool, origin_id).await?;
    Ok(recorded
        .filter(|recorded| recorded.origin.worker_agent == agent_id)
        .and_then(|recorded| recorded.channel))
}

pub async fn requester_agent(pool: &PgPool, origin_id: &str) -> Result<String, String> {
    recorded_delegation(pool, origin_id)
        .await?
        .and_then(|recorded| recorded.requester_agent)
        .ok_or_else(|| "delegation_requester_unrecorded".to_string())
}

pub async fn requester_user(pool: &PgPool, origin_id: &str) -> Result<Option<String>, String> {
    let recorded = recorded_delegation(pool, origin_id).await?;
    Ok(recorded.and_then(|recorded| recorded.requester_user))
}

#[derive(Debug)]
pub struct DelegationRow {
    pub origin_id: String,
    pub worker_agent: String,
    pub requester_agent: Option<String>,
    pub requester_user: Option<String>,
    pub channel: Option<u64>,
    pub next_check_at_ms: Option<i64>,
    pub outcome: Option<String>,
}

pub fn delegations_of(origins: &[String]) -> impl Iterator<Item = &String> {
    origins.iter().filter(|origin| {
        DelegationOrigin::parse(origin).is_some() || origins.contains(&receipt_reference(origin))
    })
}

pub async fn delegation_rows(
    pool: &PgPool,
    origin_id: Option<&str>,
) -> Result<Vec<DelegationRow>, String> {
    type Row = (
        String,
        String,
        Option<sqlx::types::Json<DelegationTerms>>,
        Option<sqlx::types::Json<CallerRoute>>,
        Option<String>,
    );
    let entities: Option<Vec<String>> =
        origin_id.map(|origin| vec![origin.to_string(), receipt_reference(origin)]);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT asked.entity_id, asked.action, asked.detail, route.value::JSONB, ended.terminal_outcome
           FROM (SELECT DISTINCT ON (entity_id) id, entity_id, action, detail FROM audit_logs
                  WHERE entity_type = $1
                    AND CASE WHEN $2::TEXT[] IS NULL
                             THEN timestamp > NOW() - make_interval(days => $3)
                               OR to_timestamp((detail->>'next_check_at_ms')::BIGINT / 1000.0)
                                  > NOW() - make_interval(hours => $5)
                             ELSE entity_id = ANY($2) END
                  ORDER BY entity_id, id) asked
           LEFT JOIN kv_meta route
                  ON route.key = asked.entity_id AND starts_with(asked.entity_id, $4)
           LEFT JOIN LATERAL (
                SELECT terminal_outcome FROM (
                    SELECT terminal_outcome FROM turns
                     WHERE consumed_origin_ids @> ARRAY[asked.entity_id]::TEXT[]
                    UNION ALL
                    SELECT terminal_outcome FROM turns_archive
                     WHERE consumed_origin_ids @> ARRAY[asked.entity_id]::TEXT[]) consumed
                 WHERE terminal_outcome IS NOT NULL LIMIT 1) ended ON TRUE
          ORDER BY asked.id",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(entities)
    .bind(LISTED_DAYS)
    .bind(REFERENCE_PREFIX)
    .bind(PUBLISH_WINDOW_HOURS)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("read delegations failed: {error}"))?;
    let mut listed = Vec::with_capacity(rows.len());
    for (entity, action, terms, route, outcome) in rows {
        let minted = || DelegationOrigin::parse(&entity);
        let Some(origin) = route.as_ref().map(|route| route.0.origin()).or_else(minted) else {
            continue;
        };
        let terms = terms.map(|terms| terms.0).unwrap_or_default();
        let own_thread = terms.thread_parent.is_some();
        let recorded = RecordedDelegation {
            origin,
            requester_agent: route.map(|r| r.0.requester_agent).or(terms.requester_agent),
            requester_user: terms.requester_user,
            channel: recorded_target(&action).map(|id| DelegatedChannel { id, own_thread }),
        };
        let outcome = match outcome {
            None => recorded.ended_as(pool).await,
            ended => ended,
        };
        listed.push(DelegationRow {
            origin_id: recorded.origin.id(),
            worker_agent: recorded.origin.worker_agent,
            requester_agent: recorded.requester_agent,
            requester_user: recorded.requester_user,
            channel: recorded.channel.map(|channel| channel.id),
            next_check_at_ms: terms.next_check_at_ms,
            outcome,
        });
    }
    Ok(listed)
}

impl RecordedDelegation {
    async fn ended_as(&self, pool: &PgPool) -> Option<String> {
        match self.state(pool).await {
            Ok(Some(InputResult::Terminal(ended) | InputResult::Retained(ended))) => {
                Some(ended.terminal_outcome)
            }
            Ok(_) => None,
            Err(error) => {
                let origin = self.origin.id();
                tracing::warn!(origin, %error, "delegation end could not be read");
                None
            }
        }
    }

    async fn state(&self, pool: &PgPool) -> Result<Option<InputResult>, String> {
        let worker = &self.origin.worker_agent;
        let bindings = crate::db::agents::load_agent_channel_bindings_pg(pool, worker)
            .await
            .map_err(|error| error.to_string())?
            .ok_or("delegation worker is not registered")?;
        let channels = origin_channels(&bindings, self.channel);
        lookup(pool, worker, &self.origin.id(), &channels).await
    }
}

type Refusal = (u16, &'static str);

pub async fn require_superseded_stopped(
    pool: &PgPool,
    requester_agent: &str,
    superseded: Option<&str>,
) -> Result<(), Refusal> {
    let Some(superseded) = superseded else {
        return Ok(());
    };
    let unconfirmed = |error: String| {
        tracing::warn!(superseded, %error, "superseded delegation could not be read");
        (503, "superseded_stop_unconfirmed")
    };
    let recorded = recorded_delegation(pool, superseded.trim())
        .await
        .map_err(unconfirmed)?
        .ok_or((404, "superseded_delegation_not_found"))?;
    if recorded.requester_agent.as_deref() != Some(requester_agent.trim()) {
        return Err((403, "superseded_requester_mismatch"));
    }
    let refusal = match recorded.state(pool).await.map_err(unconfirmed) {
        Ok(Some(InputResult::Terminal(_) | InputResult::Retained(_))) => return Ok(()),
        Ok(Some(_)) => (409, "superseded_delegation_not_stopped"),
        Ok(None) => (409, "superseded_stop_unconfirmed"),
        Err(refusal) => refusal,
    };
    let origin = &recorded.origin;
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    let content = format!(
        "⚠️ **위임 이관 보류** · 이전 실행자 `{worker}`의 정지를 확인하지 못해 새 위임을 시작하지 않았습니다.\n-# origin `{id}`"
    );
    let reason = "delegation.supersede_refused";
    if let Err(error) = stage_notice(pool, origin, SUPERSEDE_DEDUPE_PREFIX, reason, &content).await
    {
        tracing::warn!(superseded, %error, "refused delegation move was not announced");
    }
    Err(refusal)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct StopFence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_execution_id: Option<String>,
    pub requester_agent_id: String,
    pub delegation_origin_id: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum FencedTarget {
    Waiting,
    Running { message_id: u64 },
}

impl StopFence {
    pub fn from_body(body: &[u8]) -> Result<Option<Self>, &'static str> {
        const FIELDS: [&str; 3] = [
            "expected_execution_id",
            "requester_agent_id",
            "delegation_origin_id",
        ];
        let Ok(body) = serde_json::from_slice::<Value>(body) else {
            return Ok(None);
        };
        if !FIELDS.iter().any(|key| body.get(*key).is_some()) {
            return Ok(None);
        }
        serde_json::from_value::<Self>(body)
            .ok()
            .filter(|fence| {
                !fence.requester_agent_id.trim().is_empty()
                    && !fence.delegation_origin_id.trim().is_empty()
            })
            .map(Some)
            .ok_or("delegation_stop_fence_incomplete")
    }

    pub async fn target(&self, pool: &PgPool, channel_id: u64) -> Result<FencedTarget, Refusal> {
        let unavailable = |error: String| {
            tracing::warn!(channel_id, %error, "delegation stop could not read its execution");
            (503, "delegation_state_unavailable")
        };
        let recorded = recorded_delegation(pool, self.delegation_origin_id.trim())
            .await
            .map_err(unavailable)?
            .ok_or((404, "delegation_not_found"))?;
        if recorded.requester_agent.as_deref() != Some(self.requester_agent_id.trim()) {
            return Err((403, "delegation_requester_mismatch"));
        }
        let expected = self.expected_execution_id.as_deref();
        match recorded.state(pool).await.map_err(unavailable)? {
            Some(InputResult::Accepted { channel_id: at })
                if at == channel_id && expected.is_none() =>
            {
                Ok(FencedTarget::Waiting)
            }
            Some(InputResult::Running {
                channel_id: at,
                execution_id,
            }) if at == channel_id && expected.is_none_or(|id| id == execution_id) => execution_id
                .rsplit(':')
                .next()
                .and_then(|id| id.parse().ok())
                .map(|message_id| FencedTarget::Running { message_id })
                .ok_or((409, "delegation_execution_changed")),
            Some(InputResult::Terminal(_) | InputResult::Retained(_)) => {
                Err((409, "delegation_already_ended"))
            }
            Some(_) => Err((409, "delegation_execution_changed")),
            None => Err((409, "delegation_execution_unconfirmed")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationOrigin {
    pub requester_channel: u64,
    pub worker_agent: String,
    nonce: String,
    caller_id: Option<String>,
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
        };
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

    fn reference(&self) -> String {
        let caller_id = self.caller_id.as_deref();
        caller_id.map_or_else(|| self.id(), receipt_reference)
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
        })
    }
}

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
    accept_card_message_id: Option<String>,
}

impl CallerRoute {
    fn origin(&self) -> DelegationOrigin {
        DelegationOrigin {
            requester_channel: self.requester_channel,
            worker_agent: self.worker_agent.clone(),
            nonce: String::new(),
            caller_id: Some(self.origin_id.clone()),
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
             RETURNING value::JSONB",
        )
        .bind(reference)
        .bind(sqlx::types::Json(self))
        .fetch_optional(&mut **tx)
        .await?;
        Ok(row.map(|row| row.0))
    }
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
    pub accept_card_message_id: Option<String>,
    pub route: Option<Transaction<'static, Postgres>>,
}

pub async fn handoff_origin(
    pool: &PgPool,
    from_agent_id: &str,
    to_agent_id: &str,
    delegation: bool,
    origin_id: Option<&str>,
    metadata: Option<Value>,
    reply_to: Option<(u64, ProviderKind)>,
) -> Result<HandoffOrigin, (u16, &'static str)> {
    if !delegation {
        let metadata = start_metadata_with_origin(metadata, origin_id).map_err(|e| (400, e))?;
        return Ok(HandoffOrigin {
            requester_bindings: None,
            metadata,
            delegation: None,
            accept_card_message_id: None,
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
    let primary = || {
        let channel = resolve_channel(&bindings.primary_channel()?)?;
        Some((channel, bindings.resolved_primary_provider_kind()?))
    };
    let (channel, requester_provider) = reply_to
        .or_else(primary)
        .ok_or((422, "delegation_requester_has_no_channel"))?;
    if let Some(id) = caller_id {
        let mut metadata = start_metadata_with_origin(metadata, Some(id)).map_err(|e| (400, e))?;
        if id.contains('\0') {
            return Err((400, "origin_id_invalid"));
        }
        if !valid_worker(to_agent_id) {
            return Err((400, "delegation_worker_id_unsupported"));
        }
        let reference = receipt_reference(id);
        let mut route_tx = pool.begin().await.map_err(|_| unavailable)?;
        let route = CallerRoute {
            origin_id: id.to_string(),
            requester_agent: from_agent_id.to_string(),
            requester_channel: channel,
            requester_provider: requester_provider.as_str().to_string(),
            worker_agent: to_agent_id.to_string(),
            accept_card_message_id: None,
        }
        .bind(&mut route_tx, &reference)
        .await
        .map_err(|_| unavailable)?
        .ok_or((400, "origin_id_conflict"))?;
        if let Some(metadata) = metadata.as_mut() {
            metadata[REFERENCE_FIELD] = Value::String(reference);
        }
        return Ok(HandoffOrigin {
            requester_bindings: Some(bindings),
            metadata,
            delegation: Some(Delegation {
                origin: route.origin(),
                requester_provider: ProviderKind::from_str_or_unsupported(
                    &route.requester_provider,
                ),
            }),
            accept_card_message_id: route.accept_card_message_id,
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
        accept_card_message_id: None,
        route: None,
    })
}

fn target_entity(metadata: Option<&Value>, routed: bool) -> Option<String> {
    metadata_receipt_origins(metadata).find(|origin| {
        if routed {
            is_receipt_reference(origin)
        } else {
            DelegationOrigin::parse(origin).is_some()
        }
    })
}

pub async fn record_target(
    pool: &PgPool,
    metadata: Option<&Value>,
    channel: u64,
    terms: &DelegationTerms,
    route: Option<&mut Transaction<'_, Postgres>>,
) -> Result<(), String> {
    let Some(origin) = target_entity(metadata, route.is_some()) else {
        return Ok(());
    };
    let insert = sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(origin)
    .bind(format!("{TARGET_PREFIX}{channel}"))
    .bind("agent-handoff")
    .bind(sqlx::types::Json(terms));
    match route {
        Some(tx) => insert.execute(&mut **tx).await,
        None => insert.execute(pool).await,
    }
    .map(|_| ())
    .map_err(|error| format!("record delegation target failed: {error}"))
}

pub async fn keep_accept_card(
    pool: &PgPool,
    origin: &DelegationOrigin,
    message_id: &str,
) -> Result<(), String> {
    let Some(caller_id) = origin.caller_id.as_deref() else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE kv_meta SET value = (value::JSONB || jsonb_build_object(
                'accept_card_message_id', $2::TEXT))::TEXT WHERE key = $1 AND NOT (value::JSONB ? 'accept_card_message_id')",
    )
    .bind(receipt_reference(caller_id))
    .bind(message_id)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| format!("keep delegation accept card failed: {error}"))
}

pub async fn forget_refused(pool: &PgPool, origin: &DelegationOrigin) -> Result<(), String> {
    sqlx::query("DELETE FROM audit_logs WHERE entity_type = $1 AND entity_id = $2")
        .bind(TARGET_AUDIT_TYPE)
        .bind(origin.reference())
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|error| format!("forget refused delegation failed: {error}"))
}

pub async fn forget_next_check(pool: &PgPool, origin_id: &str) -> Result<(), String> {
    sqlx::query(
        "UPDATE audit_logs SET detail = detail - 'next_check_at_ms'
          WHERE entity_type = $1 AND entity_id IN ($2, $3) AND detail ? 'next_check_at_ms'",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(origin_id)
    .bind(receipt_reference(origin_id))
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| format!("forget delegation check failed: {error}"))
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
        format!("{tag}|{}", origin.reference())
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

pub fn channel_owner(
    config: Option<&Config>,
    channel: ChannelId,
    thread_parent: Option<ChannelId>,
) -> Option<u64> {
    let bound_owner = |channel| find_channel_binding(config?, channel, None)?.2.owner_id;
    bound_owner(channel).or_else(|| thread_parent.and_then(bound_owner))
}

pub struct Actor {
    owner: Option<u64>,
    user: u64,
    channel: u64,
}

impl Actor {
    pub fn for_card_click(
        config: Option<&Config>,
        bot_owner: Option<u64>,
        user: u64,
        channel: ChannelId,
        thread_parent: Option<ChannelId>,
    ) -> Self {
        let owner = channel_owner(config, channel, thread_parent).or(bot_owner);
        Self {
            owner,
            user,
            channel: channel.get(),
        }
    }
}

#[async_trait::async_trait]
pub trait DelegationControl {
    async fn input_result(&self, agent_id: &str, origin_id: &str) -> Result<Value, String>;
    async fn stop(&self, origin_id: &str) -> Result<Value, String>;
}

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
    let line = status_line(&state);
    if click == Click::Status {
        return line;
    }
    let execution = state["execution_id"].as_str();
    let stoppable = match state["consumption"].as_str() {
        Some("accepted") => execution.is_none(),
        Some("consumed") => state["terminal"].is_null() && execution.is_some(),
        _ => false,
    };
    if !stoppable {
        return format!("중단할 실행이 없습니다.\n{line}");
    }
    let refused = |reason: &str| format!("중단 요청이 받아들여지지 않았습니다: {reason}\n{line}");
    let answer = match control.stop(&origin.id()).await {
        Ok(answer) => answer,
        Err(error) => return refused(&error),
    };
    match answer["result"].as_str() {
        Some("stopped") => "⏹ 중단했습니다.".to_string(),
        Some("cancelled_before_start") => "⏹ 시작 전에 취소했습니다.".to_string(),
        Some("already_ended") => "이미 끝난 위임입니다.".to_string(),
        Some("unconfirmed") => format!(
            "⚠️ 중단을 요청했지만 끝났는지 확인하지 못했습니다. 잠시 뒤 다시 눌러 주세요.\n{line}"
        ),
        _ => refused(answer["reason"].as_str().unwrap_or("result_missing")),
    }
}

const RETAINED_LABEL: &str = "📥 실행하지 않고 보관";

fn terminal_result_label(terminal: &Value) -> &'static str {
    let present = |key: &str| terminal[key].as_str().is_some_and(|s| !s.trim().is_empty());
    let has_answer = present("final_answer_text");
    let has_body = has_answer || present("summary");
    let status = match (terminal["outcome"].as_str(), terminal["status"].as_str()) {
        (Some("completed"), Some("success")) if !has_answer => "partial",
        (Some("completed"), status) => status.unwrap_or("partial"),
        (Some(outcome @ ("failed" | "cancelled" | "empty")), _) => outcome,
        _ => return "결과 미확인",
    };
    stage_label(status, has_body)
}

fn status_line(state: &Value) -> String {
    let channel = state["channel_id"].as_str().unwrap_or("?");
    match (state["consumption"].as_str(), &state["terminal"]) {
        (Some("accepted"), _) => format!("⏳ 접수 · 대기 중 — 아직 시작 전입니다 · <#{channel}>"),
        (Some("consumed"), Value::Null) => format!("▶️ 착수 · 실행 중 · <#{channel}>"),
        (Some("consumed"), terminal) => {
            let at = terminal["confirmed_at"].as_str().unwrap_or("?");
            format!("{} · {at} · <#{channel}>", terminal_result_label(terminal))
        }
        (Some("retained"), _) => {
            let reason = short_text(state["retained_reason"].as_str().unwrap_or("?"));
            format!("{RETAINED_LABEL} · {reason} · <#{channel}>")
        }
        _ => "상태를 알 수 없습니다.".to_string(),
    }
}

fn absence_text(reason: AnswerAbsenceReason) -> &'static str {
    match reason {
        AnswerAbsenceReason::NotCompleted => "완료되지 않은 실행",
        AnswerAbsenceReason::RecordMissing => "실행 기록 없음",
        AnswerAbsenceReason::RecordMismatch => "실행 기록 불일치",
        AnswerAbsenceReason::ResultMissing => "최종 답 없음",
        AnswerAbsenceReason::ResultAmbiguous => "최종 답을 하나로 정할 수 없음",
        AnswerAbsenceReason::ResultUnverified => "최종 답을 확인하지 못함",
        AnswerAbsenceReason::ErrorResultEvent => "오류로 끝난 실행",
        AnswerAbsenceReason::NoReply => "답하지 않음으로 끝냄",
    }
}

fn result_label(details: &TerminalDetails) -> &'static str {
    stage_label(
        details.status,
        details.answer.is_some() || details.summary.is_some(),
    )
}

fn stage_label(status: &str, has_body: bool) -> &'static str {
    match status {
        "success" => "✅ 완료",
        "failed" => "❌ 실패",
        "cancelled" => "⏹ 중단됨",
        "retained" => RETAINED_LABEL,
        _ if !has_body => "∅ 빈 응답",
        _ => "⚠️ 부분 결과",
    }
}

fn clip(text: &str, limit: usize) -> (String, bool) {
    let mut chars = text.chars();
    let cut: String = chars.by_ref().take(limit).collect();
    let clipped = chars.next().is_some();
    (cut, clipped)
}

pub fn request_title(prompt: &str) -> String {
    let masked = crate::domain::tool_text::redact_sensitive_for_placeholder(prompt);
    let masked = without_secrets(&masked);
    let first_line = masked.trim().lines().next().unwrap_or_default();
    format!("위임 · {}", clip(first_line.trim_end(), TITLE_CHARS).0)
}

fn without_secrets(text: &str) -> String {
    let masked = crate::utils::redact::redact_known_secrets(text);
    crate::domain::tool_summary::redact_token_prefixes(&masked)
}

fn short_text(text: &str) -> String {
    let text = crate::domain::tool_text::redact_sensitive_for_placeholder(text);
    let (cut, clipped) = clip(&without_secrets(&text), 160);
    format!("{cut}{}", if clipped { "…" } else { "" })
}

fn result_details(receipt: &OriginReceipt, details: &TerminalDetails) -> String {
    let channel = &receipt.channel_id;
    if let Some(reason) = receipt.retained_reason.as_deref() {
        let reason = short_text(reason);
        return format!("사유: {reason}\n워커 채널 <#{channel}>에서 확인하세요.");
    }
    let line = |label: &str, text: &str| format!("\n{label}: {}", short_text(text));
    let mut tail = String::new();
    let shown = details.attempted_methods.len().min(ATTEMPTED_METHODS_SHOWN);
    if shown > 0 {
        let methods = details.attempted_methods[..shown].join(", ");
        tail += &line("시도한 방법", &methods);
    }
    if let Some(action) = details.next_human_action.as_deref() {
        tail += &line("다음 조치", action);
    }
    let answer = (details.summary.as_deref())
        .or_else(|| details.answer.as_ref().map(|answer| answer.text.as_str()));
    let body = match (answer, details.answer_absence) {
        (Some(text), _) => {
            let limit = ANSWER_PREVIEW_CHARS.saturating_sub(tail.chars().count());
            let (cut, clipped) = clip(&without_secrets(text), limit);
            if clipped {
                format!("{cut}…\n전체 답은 워커 채널 <#{channel}>에 있습니다.")
            } else {
                cut
            }
        }
        (None, Some(reason)) => format!(
            "확인된 최종 답이 없습니다({}). 워커 채널 <#{channel}>에서 확인하세요.",
            absence_text(reason)
        ),
        (None, None) => format!("결과는 워커 채널 <#{channel}>에서 확인하세요."),
    };
    format!("{body}{tail}")
}

fn result_card(
    origin: &DelegationOrigin,
    receipt: &OriginReceipt,
    details: &TerminalDetails,
    owner: ReportBy,
) -> String {
    let outcome = result_label(details);
    let blocked = if details.blocked == Some(true) {
        " · ⛔ 막힘"
    } else {
        ""
    };
    let body = match owner {
        ReportBy::ServerCard => result_details(receipt, details),
        ReportBy::Secretary => "상세 내용은 비서가 보고합니다.".to_string(),
        ReportBy::WorkerDirect => format!(
            "상세 내용은 워커가 직접 보고합니다 · <#{}>",
            receipt.channel_id
        ),
    };
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    format!("📬 **위임 결과** · `{worker}` · {outcome}{blocked}\n{body}\n-# origin `{id}`")
}

fn report_wake(origin: &DelegationOrigin, details: &TerminalDetails) -> String {
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    format!(
        "[위임 결과 보고 요청] `{worker}` 위임이 끝났습니다: {}.\n\
         `GET /api/agents/{worker}/input-result`에 아래 origin을 `origin_id`로 넣어 결과를 읽고 사용자에게 한 번 보고하세요.\n\
         origin `{id}`",
        result_label(details)
    )
}

fn check_wake(origin: &DelegationOrigin) -> String {
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    format!(
        "[위임 확인 요청] `{worker}` 위임이 다음 확인 시각까지 끝나지 않았습니다. 상태를 확인해 기다릴지 중단할지 정하고 사용자에게 알리세요.\n\
         origin `{id}`"
    )
}

fn check_notice(origin: &DelegationOrigin) -> String {
    let (worker, id) = (&origin.worker_agent, origin.card_id_text());
    format!(
        "⏰ **위임 확인 필요** · `{worker}` 위임이 다음 확인 시각까지 끝나지 않았습니다. 접수 카드의 `[상태]`로 확인하세요.\n-# origin `{id}`"
    )
}

pub struct RequesterWake {
    pub requester_agent: String,
    pub channel: u64,
    pub origin_id: String,
    pub prompt: String,
}

#[async_trait::async_trait]
pub trait RequesterWaker: Send + Sync {
    async fn wake(&self, pool: &PgPool, wake: RequesterWake) -> Result<(), String>;
}

async fn wake_requester(
    pool: &PgPool,
    waker: Option<&dyn RequesterWaker>,
    origin: &DelegationOrigin,
    prefix: &str,
    prompt: String,
) -> Result<bool, String> {
    let entity = format!("{prefix}{}", origin.id());
    let unrecorded = |error: sqlx::Error| format!("record delegation wake failed: {error}");
    let prior: Option<String> = sqlx::query_scalar(
        "SELECT action FROM audit_logs WHERE entity_type = $1 AND entity_id = $2
          ORDER BY id LIMIT 1",
    )
    .bind(WAKE_AUDIT_TYPE)
    .bind(&entity)
    .fetch_optional(pool)
    .await
    .map_err(unrecorded)?;
    if let Some(prior) = prior {
        return Ok(prior == WOKEN);
    }
    sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor)
         VALUES ($1, $2, 'attempted', $3)",
    )
    .bind(WAKE_AUDIT_TYPE)
    .bind(&entity)
    .bind(WITHHELD_AUDIT_ACTOR)
    .execute(pool)
    .await
    .map_err(unrecorded)?;
    let start = async {
        let waker = waker.ok_or("no runtime can start a requester turn")?;
        let wake = RequesterWake {
            requester_agent: requester_agent(pool, &origin.id()).await?,
            channel: origin.requester_channel,
            origin_id: format!("{prefix}{}", hex::encode(Sha256::digest(origin.id()))),
            prompt,
        };
        waker.wake(pool, wake).await
    };
    let started = tokio::time::timeout(WAKE_START_CAP, start).await;
    if let Err(error) = started.unwrap_or_else(|_| Err("requester turn start timed out".into())) {
        tracing::warn!(%entity, %error, "delegation requester was not woken");
        return Ok(false);
    }
    sqlx::query("UPDATE audit_logs SET action = $3 WHERE entity_type = $1 AND entity_id = $2")
        .bind(WAKE_AUDIT_TYPE)
        .bind(&entity)
        .bind(WOKEN)
        .execute(pool)
        .await
        .map_err(unrecorded)?;
    Ok(true)
}

async fn stage_notice(
    pool: &PgPool,
    origin: &DelegationOrigin,
    prefix: &str,
    reason_code: &str,
    content: &str,
) -> Result<(), String> {
    let origin_id = origin.id();
    let message = OutboxMessage {
        target: &format!("channel:{}", origin.requester_channel),
        content,
        bot: UtilityBotRole::Notify.alias(),
        source: crate::services::message_outbox::LIFECYCLE_NOTIFIER_SOURCE,
        reason_code: Some(reason_code),
        session_key: Some(&origin_id),
    };
    let dedupe = format!("{prefix}{origin_id}");
    crate::services::message_outbox::enqueue_outbox_pg_with_exact_origin(
        pool, message, &dedupe, None, None, None, None,
    )
    .await
    .map(|_| ())
    .map_err(|error| format!("stage {reason_code} failed: {error:?}"))
}

pub async fn wake_overdue_delegations(
    pool: &PgPool,
    waker: Option<&dyn RequesterWaker>,
) -> Result<usize, String> {
    let overdue: Vec<(String, Option<sqlx::types::Json<CallerRoute>>)> = sqlx::query_as(
        "SELECT due.origin_id, due.route FROM (
             SELECT DISTINCT ON (a.entity_id) a.entity_id, route.value::JSONB AS route,
                    COALESCE(route.value::JSONB->>'origin_id', a.entity_id) AS origin_id,
                    COALESCE(route.value::JSONB->>'worker_agent',
                             split_part(a.entity_id, ':', 4)) AS worker,
                    to_timestamp((a.detail->>'next_check_at_ms')::BIGINT / 1000.0) AS check_at
               FROM audit_logs a
               LEFT JOIN kv_meta route ON route.key = a.entity_id AND starts_with(a.entity_id, $4)
              WHERE a.entity_type = $1 AND a.detail->>'next_check_at_ms' IS NOT NULL
              ORDER BY a.entity_id, a.id
         ) due
         WHERE due.check_at BETWEEN NOW() - make_interval(hours => $2) AND NOW()
           AND NOT EXISTS (SELECT 1 FROM global_stop)
           AND NOT EXISTS (SELECT 1 FROM message_outbox m WHERE m.dedupe_key = $3 || due.origin_id)
           AND NOT EXISTS (SELECT 1 FROM audit_logs w WHERE w.entity_type = $6
                              AND w.entity_id = $7 || due.origin_id AND w.action = $8)
           AND NOT EXISTS (
                SELECT 1 FROM (
                    SELECT agent_id, terminal_outcome FROM turns
                     WHERE consumed_origin_ids @> ARRAY[due.entity_id]::TEXT[]
                    UNION ALL
                    SELECT agent_id, terminal_outcome FROM turns_archive
                     WHERE consumed_origin_ids @> ARRAY[due.entity_id]::TEXT[]
                ) ended
                WHERE ended.terminal_outcome IS NOT NULL
                  AND (ended.agent_id IS NULL OR ended.agent_id = due.worker))
         ORDER BY due.check_at LIMIT $5",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(PUBLISH_WINDOW_HOURS)
    .bind(CHECK_DEDUPE_PREFIX)
    .bind(REFERENCE_PREFIX)
    .bind(PUBLISH_BATCH)
    .bind(WAKE_AUDIT_TYPE)
    .bind(CHECK_WAKE_PREFIX)
    .bind(WOKEN)
    .fetch_all(pool)
    .await
    .map_err(|error| format!("read overdue delegations failed: {error}"))?;
    let mut woken = 0;
    for (origin_id, route) in overdue {
        let origin = route
            .map(|route| route.0.origin())
            .or_else(|| DelegationOrigin::parse(&origin_id));
        let Some(origin) = origin else {
            continue;
        };
        if !wake_requester(pool, waker, &origin, CHECK_WAKE_PREFIX, check_wake(&origin)).await? {
            let content = check_notice(&origin);
            let reason = "delegation.check";
            stage_notice(pool, &origin, CHECK_DEDUPE_PREFIX, reason, &content).await?;
        }
        woken += 1;
    }
    Ok(woken)
}

#[cfg(any(test, feature = "test-support"))]
pub async fn publish_result_cards(
    pool: &PgPool,
    waker: Option<&dyn RequesterWaker>,
) -> Result<usize, String> {
    publish_result_card_batch(pool, waker)
        .await
        .map(|batch| batch.staged)
}

#[derive(Default)]
struct PublishedBatch {
    staged: usize,
    withheld: usize,
    awaiting_record: usize,
}

fn awaits_record(receipt: &OriginReceipt, details: &TerminalDetails) -> bool {
    details.answer_absence == Some(AnswerAbsenceReason::RecordMissing)
        && chrono::Utc::now() - receipt.terminal_confirmed_at < RECORD_GRACE
}

type DueCard = (
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    chrono::DateTime<chrono::Utc>,
    Option<String>,
    String,
    Option<String>,
    Option<sqlx::types::Json<DelegationTerms>>,
    Option<sqlx::types::Json<CallerRoute>>,
);

async fn publish_result_card_batch(
    pool: &PgPool,
    waker: Option<&dyn RequesterWaker>,
) -> Result<PublishedBatch, String> {
    let due: Vec<DueCard> = sqlx::query_as(
        "SELECT t.turn_id, COALESCE(t.thread_id, t.channel_id), t.agent_id, t.provider, t.terminal_outcome, t.terminal_confirmed_at, t.retained_reason,
                COALESCE(route.value::JSONB->>'origin_id', o.origin),
                target.action, target.detail, route.value::JSONB
               FROM turns t CROSS JOIN LATERAL unnest(t.consumed_origin_ids) AS o(origin)
               LEFT JOIN LATERAL (SELECT a.action, a.detail FROM audit_logs a
                                   WHERE a.entity_type = $8 AND a.entity_id = o.origin
                                   ORDER BY a.id LIMIT 1) target ON TRUE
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
    let mut batch = PublishedBatch::default();
    for (
        turn_id,
        channel_id,
        agent_id,
        provider,
        terminal_outcome,
        terminal_confirmed_at,
        retained_reason,
        origin_id,
        target,
        terms,
        route,
    ) in due
    {
        let origin = route
            .map(|route| route.0.origin())
            .or_else(|| DelegationOrigin::parse(&origin_id));
        let Some(origin) = origin else {
            continue;
        };
        let agent = agent_id.as_deref().map(str::trim).filter(|a| !a.is_empty());
        let target = target.as_deref().and_then(recorded_target);
        if let Some(reason) = origin_mismatch(&origin, agent, &channel_id, target) {
            withhold_result(pool, &origin_id, &turn_id, reason).await?;
            batch.withheld += 1;
            continue;
        }
        let receipt = OriginReceipt {
            turn_id,
            channel_id,
            provider,
            terminal_outcome,
            terminal_confirmed_at,
            retained_reason,
        };
        let details = terminal_details(pool, &receipt, &origin.worker_agent).await?;
        if awaits_record(&receipt, &details) {
            batch.awaiting_record += 1;
            continue;
        }
        let report_by = terms.map(|terms| terms.0.report_by).unwrap_or_default();
        let mut owner = report_by.body_owner(&details);
        if owner == ReportBy::Secretary {
            let prompt = report_wake(&origin, &details);
            if !wake_requester(pool, waker, &origin, REPORT_WAKE_PREFIX, prompt).await? {
                owner = ReportBy::ServerCard;
            }
        }
        let content = result_card(&origin, &receipt, &details, owner);
        let reason = "delegation.result";
        stage_notice(pool, &origin, RESULT_DEDUPE_PREFIX, reason, &content).await?;
        batch.staged += 1;
    }
    Ok(batch)
}

fn recorded_target(action: &str) -> Option<u64> {
    action.strip_prefix(TARGET_PREFIX)?.parse().ok()
}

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
    waker: Option<std::sync::Arc<dyn RequesterWaker>>,
    wakeups: impl futures::Stream<Item = ()> + Send,
    fallback: std::time::Duration,
) {
    use futures::StreamExt;

    let wakeups = wakeups.fuse();
    tokio::pin!(wakeups);
    loop {
        if let Err(error) = wake_overdue_delegations(&pool, waker.as_deref()).await {
            tracing::warn!(%error, "overdue delegations not checked");
        }
        let delay = match publish_result_card_batch(&pool, waker.as_deref()).await {
            Ok(batch) if batch.staged + batch.withheld >= PUBLISH_BATCH as usize => continue,
            Ok(batch) if batch.awaiting_record > 0 => fallback.min(RECHECK_DELAY),
            Ok(_) => fallback,
            Err(error) => {
                tracing::warn!(%error, "delegation result cards not staged");
                fallback.min(RECHECK_DELAY)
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

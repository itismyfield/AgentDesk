use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};

use super::input_result::{
    AnswerAbsenceReason, DelegatedChannel, InputResult, OriginChannel, awaits_record,
    details_from_events, lookup, origin_channels, overdue_reason, resolve_channel,
    start_metadata_with_delegation, start_metadata_with_origin, transcript_events,
};
use super::origin_metadata::{
    ORIGIN_PREFIX, REFERENCE_FIELD, REFERENCE_PREFIX, is_receipt_reference,
    metadata_receipt_origins,
};
use crate::config::Config;
use crate::db::postgres::shared_config;
use crate::db::turns::{OriginReceipt, find_agent_input_receipt};
use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::channel_owner;
use adk_runtime::services::tui_task_card::{markdown_fence_marker, strip_markdown_line_prefix};

pub mod thread_worker;
pub mod user_stop;

const NONCE_LEN: usize = 16;
const CUSTOM_ID_MAX: usize = 100;
const PUBLISH_WINDOW_HOURS: i32 = 24;

const RECHECK_DELAY: std::time::Duration = std::time::Duration::from_secs(5);
const NETWORK_LEASE_SECS: i64 = 35;
const LISTED_DAYS: i32 = 7;
const TARGET_AUDIT_TYPE: &str = "delegation_target";
const TARGET_PREFIX: &str = "channel=";
const TITLE_CHARS: usize = 40;
pub const CARD_TEXT_LIMIT: usize = 4000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct DelegationTerms {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requester_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requester_user: Option<String>,
    pub silent: bool,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub request: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub request_hash: String,
    pub requester_channel: u64,
    pub requester_provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_check_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_parent: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requester_key: Option<String>,
}

impl DelegationTerms {
    pub fn set_request(&mut self, prompt: &str, task: Option<&str>) {
        self.request_hash = user_stop::fingerprint(prompt);
        self.request = masked_text(prompt);
        self.title = task.map_or_else(|| title(&self.request), request_title);
    }

    pub fn from_request(
        delegation: bool,
        requester_agent: &str,
        expect_reply: Option<bool>,
        next_check_at: Option<&str>,
        supersedes: Option<&str>,
    ) -> Result<Self, &'static str> {
        if !delegation {
            let asked = next_check_at.is_some() || supersedes.is_some();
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
            requester_agent: Some(requester_agent.trim().to_string()),
            silent: expect_reply == Some(false),
            next_check_at_ms,
            ..Self::default()
        })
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
    if crate::db::decisions::event_of_origin(origin_id).is_some() {
        let target: Option<(String, bool)> = sqlx::query_as(
            "SELECT e.logical_channel_id, e.logical_channel_id <> r.logical_channel_id
             FROM decision_input_events e JOIN decision_requests r USING (request_id)
             WHERE e.origin=$1 AND e.requester_agent_id=$2 AND e.event_id=e.request_id",
        )
        .bind(origin_id)
        .bind(agent_id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
        if let Some((channel, own_thread)) = target
            && let Ok(id) = channel.parse()
        {
            return Ok(Some(DelegatedChannel { id, own_thread }));
        }
    }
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
    pub user_stopped_until: Option<chrono::DateTime<chrono::Utc>>,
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
        Option<chrono::DateTime<chrono::Utc>>,
    );
    let entities: Option<Vec<String>> =
        origin_id.map(|origin| vec![origin.to_string(), receipt_reference(origin)]);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT asked.entity_id, asked.action, asked.detail, route.value::JSONB, ended.terminal_outcome,
              CASE WHEN NOT asked.detail ? 'user_released_at' AND (asked.detail->>'user_stopped_at')::timestamptz + interval '24 hours'>clock_timestamp()
                   THEN (asked.detail->>'user_stopped_at')::timestamptz + interval '24 hours' END
           FROM (SELECT DISTINCT ON (entity_id) id, entity_id, action, detail FROM audit_logs
                  WHERE entity_type = $1
                    AND CASE WHEN $2::TEXT[] IS NULL
                             THEN timestamp > NOW() - make_interval(days => $3)
                               OR (detail->>'user_stopped_at')::timestamptz + interval '24 hours'>clock_timestamp()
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
    for (entity, action, terms, route, outcome, user_stopped_until) in rows {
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
            user_stopped_until,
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

    async fn channels(&self, pool: &PgPool) -> Result<Vec<OriginChannel>, String> {
        let bindings =
            crate::db::agents::load_agent_channel_bindings_pg(pool, &self.origin.worker_agent)
                .await
                .map_err(|error| error.to_string())?
                .ok_or("delegation worker is not registered")?;
        Ok(origin_channels(&bindings, self.channel))
    }

    async fn state(&self, pool: &PgPool) -> Result<Option<InputResult>, String> {
        let origin = &self.origin;
        let channels = self.channels(pool).await?;
        lookup(pool, &origin.worker_agent, &origin.id(), &channels).await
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
    change(pool, &recorded.origin.reference(), json!({"hold":true}))
        .await
        .map_err(unconfirmed)?;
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
        match parse_click(&Click::Stop.custom_id(&origin)) {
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

    pub fn reference(&self) -> String {
        let caller_id = self.caller_id.as_deref();
        caller_id.map_or_else(|| self.id(), receipt_reference)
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
        let encode = |error| sqlx::Error::Encode(Box::new(error));
        let route = serde_json::to_value(self).map_err(encode)?;
        let kept = shared_config::bind_delegation_route(&mut **tx, reference, route).await?;
        kept.map(serde_json::from_value)
            .transpose()
            .map_err(|error| sqlx::Error::Decode(Box::new(error)))
    }
}

fn receipt_reference(origin_id: &str) -> String {
    [REFERENCE_PREFIX, &hex::encode(Sha256::digest(origin_id))].concat()
}

pub async fn bound_worker(pool: &PgPool, id: &str) -> Result<Option<String>, sqlx::Error> {
    shared_config::value(pool, &receipt_reference(id))
        .await?
        .map(|value| serde_json::from_str::<CallerRoute>(&value).map(|route| route.worker_agent))
        .transpose()
        .map_err(|error| sqlx::Error::Decode(Box::new(error)))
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
    let mut detail = json!(terms);
    if terms.next_check_at_ms.is_some() {
        detail["overdue_count"] = json!(0);
    }
    if let Some(raw) = metadata_receipt_origins(metadata).next() {
        detail["original"] = json!(raw);
    }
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

pub async fn recorded_request(
    pool: &PgPool,
    origin: &DelegationOrigin,
    worker: u64,
) -> Result<Value, String> {
    let (action, state): (String, Value) = sqlx::query_as(
        "SELECT action, detail || jsonb_build_object('start',extract(epoch FROM timestamp)::bigint)
         FROM audit_logs WHERE entity_type=$1 AND entity_id=$2 ORDER BY id LIMIT 1",
    )
    .bind(TARGET_AUDIT_TYPE)
    .bind(origin.reference())
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    if recorded_target(&action) != Some(worker) {
        return Err("delegation target changed".into());
    }
    Ok(state)
}

pub async fn keep_accept_card(
    pool: &PgPool,
    origin: &DelegationOrigin,
    address: Value,
) -> Result<(), String> {
    change(pool, &origin.reference(), json!({"card":address})).await?;
    let message_id = address["id"].as_str().ok_or("missing card id")?;
    let Some(caller_id) = origin.caller_id.as_deref() else {
        return Ok(());
    };
    shared_config::merge_absent_kv_meta_field(
        pool,
        &receipt_reference(caller_id),
        "accept_card_message_id",
        message_id,
    )
    .await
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

pub async fn link_turn(db: &PgPool, ids: &[String], turn: &str, nonce: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE audit_logs SET detail=detail || jsonb_build_object('worker_turn',$2::text,'worker_nonce',$3::text)
        WHERE entity_type='delegation_target' AND entity_id=ANY($1) AND detail->>'original'=ANY($1)
          AND action='channel=' || split_part($2,':',2) AND detail ? 'next_check_at_ms' AND NOT detail ? 'done'")
        .bind(ids).bind(turn).bind(nonce).execute(db).await.map(drop)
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
    Stop,
    Restart,
}

impl Click {
    pub fn custom_id(self, origin: &DelegationOrigin) -> String {
        let action = match self {
            Self::Stop => "stop",
            Self::Restart => "restart",
        };
        format!("dlg-{action}|{}", origin.reference())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CardOrigin {
    Minted(DelegationOrigin),
    Reference(String),
}

impl CardOrigin {
    pub async fn resolve(self, pool: Option<&PgPool>) -> Result<DelegationOrigin, String> {
        let pool = pool.ok_or("delegation route unavailable")?;
        let key = match self {
            Self::Minted(origin) => origin.id(),
            Self::Reference(reference) => reference,
        };
        let raw: Option<Option<String>> = sqlx::query_scalar(
            "SELECT detail->>'original' FROM audit_logs WHERE entity_type=$1 AND entity_id=$2 AND actor='agent-handoff' ORDER BY id LIMIT 1",
        ).bind(TARGET_AUDIT_TYPE).bind(&key).fetch_optional(pool).await
            .map_err(|_| "delegation route unavailable")?;
        let raw = raw.ok_or("delegation route missing")?;
        let raw = raw.as_deref().unwrap_or(&key);
        recorded_delegation(pool, raw)
            .await?
            .filter(|d| d.channel.is_some() && d.origin.id() == raw && d.origin.reference() == key)
            .map(|d| d.origin)
            .ok_or_else(|| "delegation route missing".into())
    }
}

pub fn parse_click(custom_id: &str) -> Option<(Click, CardOrigin)> {
    if custom_id.len() > CUSTOM_ID_MAX {
        return None;
    }
    let (action, origin) = custom_id.split_once('|')?;
    let click = match action {
        "dlg-stop" => Click::Stop,
        "dlg-restart" => Click::Restart,
        _ => return None,
    };
    let origin = if is_receipt_reference(origin) {
        CardOrigin::Reference(origin.to_string())
    } else {
        CardOrigin::Minted(DelegationOrigin::parse(origin)?)
    };
    Some((click, origin))
}

pub struct Actor {
    restart_allowed: bool,
    owner: Option<u64>,
    user: u64,
    channel: u64,
}

impl Actor {
    pub fn with_restart_permission(mut self, allowed: bool) -> Self {
        self.restart_allowed = allowed;
        self
    }

    pub fn for_card_click(
        config: Option<&Config>,
        bot_owner: Option<u64>,
        user: u64,
        channel: u64,
        thread_parent: Option<u64>,
    ) -> Self {
        let owner = channel_owner(config, channel, thread_parent).or(bot_owner);
        Self {
            restart_allowed: false,
            owner,
            user,
            channel,
        }
    }
}

#[async_trait::async_trait]
pub trait DelegationControl {
    async fn control(
        &self,
        origin: &DelegationOrigin,
        user: u64,
        click: Click,
    ) -> Result<Value, String>;
}

pub async fn click_reply(
    control: &(dyn DelegationControl + Sync),
    click: Click,
    origin: &DelegationOrigin,
    actor: &Actor,
) -> String {
    if click == Click::Restart {
        if !actor.restart_allowed || actor.channel != origin.requester_channel {
            return "이 채널에서 허용된 사용자만 다시 시작할 수 있어요.".into();
        }
    } else if actor.owner != Some(actor.user) || actor.channel != origin.requester_channel {
        return "이 위임 카드는 비서 채널 소유자만 이 채널에서 조작할 수 있습니다.".to_string();
    }
    let reply = control.control(origin, actor.user, click).await;
    if click == Click::Restart {
        return match reply {
            Ok(answer) if answer["result"] == "restarted" => "다시 맡겼어요.",
            Err(reason) => match reason.as_str() {
                "restart_already_released" => "이 카드에는 다시 시작할 요청이 남아 있지 않아요. 이미 재개했거나 이전 기록이 정리됐어요.",
                "restart_changed" => "처리 중에 위임 상태가 바뀌었어요. 위임 카드를 다시 확인해 주세요.",
                "restart_ended" => "이미 끝난 위임이라 다시 시작할 수 없어요.",
                "restart_not_stopped" => "사용자가 멈춘 위임이 아니에요.",
                "restart_claimed" => "다른 누름을 처리하고 있어요. 잠시 뒤 확인해 주세요.",
                "restart_missing" => "원래 요청 기록이 없어 이 카드로 다시 시작할 수 없어요.",
                "restart_newer_stop" => "더 최근에 멈춘 요청이 있어요. 그 카드에서 다시 시작해 주세요.",
                "agent not found" | "agent_not_found" | "delegation_requester_not_found" => "위임에 필요한 에이전트를 찾을 수 없어요.",
                "session owner worker node is missing" | "session owner worker node is stale" => "맡은 컴퓨터가 꺼져 있거나 연결되지 않았어요. 연결되면 다시 눌러 주세요.",
                "invalid_restart" => "이 누름은 이미 처리됐거나 유효 시간이 지났어요. 위임 상태를 확인해 주세요.",
                _ => "접수 여부를 확인하지 못했어요. 연결 상태를 확인하고 같은 카드에서 다시 눌러 주세요.",
            },
            _ => "다시 시작 여부를 확인하지 못했어요.",
        }.into();
    }
    let answer = reply.unwrap_or_default();
    if let Ok(until) = chrono::DateTime::<chrono::Utc>::deserialize(&answer["user_stopped_until"]) {
        let until = until.timestamp();
        let status = if answer["result"] == "cancelled_before_start" {
            "시작 전에 취소했습니다."
        } else {
            "중단했습니다."
        };
        return format!("⏹ {status} 사용자가 멈춰 <t:{until}:F>까지 쉬어요.");
    }
    match answer["result"].as_str() {
        Some("stopped") => "⏹ 중단했습니다.".into(),
        Some("cancelled_before_start") => "⏹ 시작 전에 취소했습니다.".into(),
        Some("already_ended") => {
            "맡은 턴은 끝났어요. 남은 작업은 작업 채널에서 멈춰 주세요.".into()
        }
        _ => "⚠️ 중단 여부를 확인하지 못했습니다. 잠시 뒤 다시 눌러 주세요.".into(),
    }
}

fn clip(text: &str, limit: usize) -> (String, bool) {
    let mut chars = text.chars();
    let cut: String = chars.by_ref().take(limit).collect();
    let clipped = chars.next().is_some();
    (cut, clipped)
}

fn request_title(prompt: &str) -> String {
    title(&masked_text(prompt))
}

fn title(masked: &str) -> String {
    static BOLD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(^|[^0-9A-Za-z_])\*\*([^*\s/](?:.*?[^*\s/])??)\*\*")
            .expect("valid bold markdown regex")
    });
    let first_line = masked.trim().lines().next().unwrap_or_default().trim_end();
    let plain = BOLD.replace_all(strip_markdown_line_prefix(first_line), "$1$2");
    format!("위임 · {}", clip(plain.trim(), TITLE_CHARS).0)
}

pub fn masked_text(text: &str) -> String {
    let masked = crate::domain::tool_text::redact_sensitive_for_placeholder(text);
    let masked = crate::utils::redact::redact_known_secrets(&masked);
    crate::domain::tool_summary::redact_token_prefixes(&masked)
}

fn short_text(text: &str) -> String {
    let (cut, clipped) = clip(&masked_text(text), 160);
    format!("{cut}{}", if clipped { "…" } else { "" })
}

pub struct RequesterWake {
    pub requester_agent: String,
    pub channel: u64,
    pub origin_id: String,
    pub prompt: String,
}

pub enum WakeOutcome {
    Submitted,
    TargetUnavailable,
}

#[async_trait::async_trait]
pub trait RequesterWaker: Send + Sync {
    async fn edit(
        &self,
        origin: &DelegationOrigin,
        worker: u64,
        details: &Value,
    ) -> Result<(), String>;
    async fn wake(&self, pool: &PgPool, wake: RequesterWake) -> Result<WakeOutcome, String>;
    async fn refresh_routine_cards(&self, _pool: &PgPool) -> Result<bool, String> {
        Ok(false)
    }
}

fn recorded_target(action: &str) -> Option<u64> {
    action.strip_prefix(TARGET_PREFIX)?.parse().ok()
}

async fn change<'e>(
    db: impl sqlx::PgExecutor<'e>,
    key: &str,
    patch: Value,
) -> Result<bool, String> {
    sqlx::query("WITH changed AS (
        UPDATE audit_logs SET detail=detail || $2::jsonb ||
            CASE WHEN $2 ? 'card' OR $2 ? 'answer' THEN '{}'::jsonb ELSE '{\"dirty\":true}'::jsonb END
        WHERE id=(SELECT id FROM audit_logs WHERE entity_type='delegation_target' AND entity_id=$1 ORDER BY id LIMIT 1)
          AND (NOT detail ? 'mixed' OR NOT $2 ? 'done' OR $2->>'preview'='')
          AND NOT detail @> $2::jsonb AND (NOT detail ? 'done' OR $2 ? 'card' OR $2 ? 'late'
              OR (detail->>'missing'='true' AND NOT detail ? 'late' AND NOT $2 ? 'phase'
                  AND ($2 ? 'overdue' OR $2 ? 'overdue_count')))
          AND (NOT detail ? 'mixed' OR NOT $2 ? 'preview' OR $2 ? 'done' OR $2->>'preview'='')
          AND (NOT detail ? 'card' OR NOT $2 ? 'card')
          AND (NOT $2 ? 'overdue_count' OR COALESCE((detail->>'overdue_count')::int+1,0)=($2->>'overdue_count')::int)
          AND ((NOT $2 ? 'overdue_count' AND $2->>'overdue' IS DISTINCT FROM 'true')
              OR (detail ? 'next_check_at_ms' AND NOT detail ? 'user_stopped_at' AND NOT EXISTS (SELECT FROM global_stop)))
        RETURNING detail) SELECT pg_notify('adk_delegation_result','') FROM changed
        WHERE NOT $2 ? 'answer' OR detail ? 'dirty'")
        .bind(key).bind(patch).fetch_optional(db).await.map(|r|r.is_some()).map_err(|e| e.to_string())
}

fn preview(text: &str) -> String {
    let lines = text
        .lines()
        .filter(|s| !s.trim().is_empty() && markdown_fence_marker(s).is_none())
        .map(short_text);
    let mut last: Vec<_> = lines.rev().take(2).collect();
    last.reverse();
    last.join("\n")
}

fn other_input(origin: &DelegationOrigin, inputs: &[String]) -> bool {
    let (raw, key) = (origin.id(), origin.reference());
    !inputs.contains(&raw) || inputs.iter().any(|id| id != &raw && id != &key)
}

pub async fn progress(
    pool: &PgPool,
    inputs: &[String],
    channel: u64,
    answer: &str,
    mixed: bool,
    delivered: Option<u64>,
) {
    for raw in delegations_of(inputs) {
        let Ok(Some(d)) = recorded_delegation(pool, raw).await else {
            continue;
        };
        if d.channel.is_none_or(|at| at.id != channel) || !inputs.contains(&d.origin.reference()) {
            continue;
        }
        let patch = if mixed || other_input(&d.origin, inputs) {
            json!({"mixed":true,"preview":""})
        } else if let Some(message) = delivered {
            json!({"answer":message})
        } else {
            let declaration = super::input_result::declaration(answer);
            let visible = declaration
                .as_ref()
                .map_or(answer, |v| v["summary"].as_str().unwrap_or_default());
            let preview = preview(visible);
            if preview.is_empty() && declaration.is_none() {
                continue;
            }
            json!({"preview":preview})
        };
        if let Err(error) = change(pool, &d.origin.reference(), patch).await {
            tracing::warn!(%error,"delegation progress unavailable");
        }
    }
}

async fn warn_deferred<'e>(
    db: impl sqlx::PgExecutor<'e>,
    id: i64,
    state: &Value,
    field: &str,
    error: &str,
) -> Result<(), sqlx::Error> {
    let digest = hex::encode(Sha256::digest(error));
    let changed = sqlx::query(
        "UPDATE audit_logs SET detail=detail || jsonb_build_object($2::text,$3::text)
          || CASE WHEN $2='wake_error' AND detail ? 'wake_error'
              THEN jsonb_build_object('wake_after',ceil(extract(epoch FROM clock_timestamp()))::bigint+60)
              ELSE '{}'::jsonb END
         WHERE id=$1 AND ($2='wake_error' OR detail->>($2::text) IS DISTINCT FROM $3)",
    )
    .bind(id)
    .bind(field)
    .bind(&digest)
    .execute(db)
    .await?;
    if changed.rows_affected() > 0 && state[field] != digest {
        tracing::warn!(%error, field, "delegation delivery deferred");
    }
    Ok(())
}

pub(super) fn lease_ttl() -> u64 {
    crate::config::snapshot().map_or_else(crate::config::default_cluster_lease_ttl_secs, |config| {
        config.cluster.lease_ttl_secs
    })
}

struct DetailLeaseGuard {
    pool: PgPool,
    id: i64,
    lease_key: &'static str,
    until_key: &'static str,
    lease: String,
    active: bool,
}

impl DetailLeaseGuard {
    fn new(
        pool: PgPool,
        id: i64,
        lease_key: &'static str,
        until_key: &'static str,
        lease: String,
    ) -> Self {
        Self {
            pool,
            id,
            lease_key,
            until_key,
            lease,
            active: true,
        }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for DetailLeaseGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let pool = self.pool.clone();
        let id = self.id;
        let lease_key = self.lease_key;
        let until_key = self.until_key;
        let lease = self.lease.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = sqlx::query(
                    "UPDATE audit_logs SET detail=detail-$2::text-$3::text
                     WHERE id=$1 AND detail->>($2::text)=$4",
                )
                .bind(id)
                .bind(lease_key)
                .bind(until_key)
                .bind(&lease)
                .execute(&pool)
                .await;
            });
        }
    }
}

async fn wake_requester(
    pool: &PgPool,
    waker: &dyn RequesterWaker,
    origin: &DelegationOrigin,
    worker: u64,
    state: &Value,
) -> anyhow::Result<()> {
    let mut key = wake_key(&origin.id());
    if state["late"] == true {
        key.push_str(":late")
    }
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let provider = state["requester_provider"].as_str().unwrap_or_default();
    let late = state["late"] == true;
    let lease = uuid::Uuid::new_v4().simple().to_string();
    let confirmed = "SELECT EXISTS(
         SELECT FROM turns WHERE consumed_origin_ids @> ARRAY[$1]::text[]
         UNION ALL SELECT FROM turns_archive WHERE consumed_origin_ids @> ARRAY[$1]::text[])";

    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('delegation_wake'), hashtext($1))")
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    let pending: Option<(i64, bool)> = sqlx::query_as(
        "SELECT id, detail->>'user_stopped_at' IS NOT NULL
         FROM (SELECT id, detail FROM audit_logs WHERE entity_type='delegation_target'
            AND entity_id=$1 ORDER BY id LIMIT 1) a
         WHERE (detail ? 'late')=$2 AND detail->>'woken' IS DISTINCT FROM 'true'
         AND NOT detail ? 'wake_rejected'
         AND COALESCE((detail->>'wake_after')::bigint,0)<=extract(epoch FROM now())
         AND COALESCE((detail->>'wake_lease_until')::bigint,0)<=floor(extract(epoch FROM clock_timestamp()))::bigint
         AND NOT EXISTS (SELECT FROM global_stop)
         AND COALESCE((SELECT status='active' AND owner_instance_id=$3 FROM intake_session_owners
           WHERE provider=a.detail->>'requester_provider' AND raw_channel_id=a.detail->>'requester_channel'
           ORDER BY generation DESC LIMIT 1 FOR SHARE),true)",
    )
    .bind(origin.reference())
    .bind(late)
    .bind(&local)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((id, marked)) = pending else {
        return Ok(());
    };
    let already_seen: bool = sqlx::query_scalar(confirmed)
        .bind(&key)
        .fetch_one(&mut *tx)
        .await?;
    if already_seen {
        sqlx::query(
            "UPDATE audit_logs SET detail=detail-'wake_error'-'wake_after'-'wake_lease'-'wake_lease_until'
             || jsonb_build_object('woken',true)
             WHERE id=$1 AND (detail ? 'late')=$2",
        )
        .bind(id)
        .bind(late)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok(());
    }
    sqlx::query(
        "UPDATE audit_logs SET detail=detail || jsonb_build_object(
            'wake_lease',$2::text,
            'wake_lease_until',ceil(extract(epoch FROM clock_timestamp()))::bigint+$3)
         WHERE id=$1 AND (detail ? 'late')=$4",
    )
    .bind(id)
    .bind(&lease)
    .bind(NETWORK_LEASE_SECS)
    .bind(late)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    let mut guard = DetailLeaseGuard::new(
        pool.clone(),
        id,
        "wake_lease",
        "wake_lease_until",
        lease.clone(),
    );
    let clear_lease = async || {
        let _ = sqlx::query(
            "UPDATE audit_logs SET detail=detail-'wake_lease'-'wake_lease_until'
             WHERE id=$1 AND detail->>'wake_lease'=$2",
        )
        .bind(id)
        .bind(&lease)
        .execute(pool)
        .await;
    };

    let requester_agent = match requester_agent(pool, &origin.id()).await {
        Ok(agent) => agent,
        Err(error) => {
            clear_lease().await;
            guard.disarm();
            return Err(anyhow::Error::msg(error));
        }
    };
    use crate::services::cluster::intake_router_hook::SessionOwnerResolution;
    match SessionOwnerResolution::handoff_owner(
        pool,
        &requester_agent,
        provider,
        &origin.requester_channel.to_string(),
        &local,
        crate::services::cluster::node_registry::list_worker_nodes(pool, lease_ttl()),
    )
    .await
    {
        Ok(Some(owner)) if owner != local => {
            clear_lease().await;
            guard.disarm();
            return Ok(());
        }
        Err(error) => {
            let mut tx = pool.begin().await?;
            sqlx::query(
                "UPDATE audit_logs SET detail=detail-'wake_lease'-'wake_lease_until'
                 WHERE id=$1 AND detail->>'wake_lease'=$2",
            )
            .bind(id)
            .bind(&lease)
            .execute(&mut *tx)
            .await?;
            warn_deferred(&mut *tx, id, state, "wake_error", &error).await?;
            tx.commit().await?;
            guard.disarm();
            return Ok(());
        }
        _ => {}
    }
    let request = state
        .get("request")
        .unwrap_or(&state["title"])
        .as_str()
        .unwrap_or_default();
    let stopped = if marked && matches!(state["phase"].as_str(), Some("cancelled" | "partial")) {
        match find_agent_input_receipt(
            pool,
            &origin.reference(),
            &origin.worker_agent,
            &[worker.to_string()],
        )
        .await
        {
            Ok(receipt) => receipt.is_some_and(|receipt| {
                receipt.terminal_outcome == "cancelled" && receipt.retained_reason.is_none()
            }),
            Err(error) => {
                clear_lease().await;
                guard.disarm();
                return Err(error.into());
            }
        }
    } else {
        false
    };
    let (notice, title) = if stopped {
        (
            "사용자가 이 일을 멈췄어요. 다시 하지 말고, 사용자가 시키면 그때 하세요.\n",
            "멈춘 일",
        )
    } else {
        ("", "맡긴 내용")
    };
    let assignment = format!(
        "{notice}담당 에이전트 · {}\n{title}\n{request}",
        origin.worker_agent
    );
    let wake = RequesterWake {
        requester_agent,
        channel: origin.requester_channel,
        origin_id: key.clone(),
        prompt: if state["mixed"] == true {
            format!(
                "{assignment}\n위임 결과를 <#{worker}>에서 직접 확인하도록 요청자에게 알려 주세요."
            )
        } else {
            let mut result = state["result"]
                .as_str()
                .filter(|text| !text.is_empty())
                .or_else(|| state["preview"].as_str())
                .unwrap_or_default()
                .split('\n')
                .filter(|line| markdown_fence_marker(line).is_none())
                .collect::<Vec<_>>()
                .join("\n");
            if state["result_clipped"] == true {
                result.push_str(&format!(
                    "\n결과가 길어 여기까지만 보냈어요. 전체는 <#{worker}>에서 확인하세요."
                ));
            }
            format!(
                "{assignment}\n위임 결과 ({}). 요청자에게 알려 주세요.\n{result}\n{}",
                state["phase"].as_str().unwrap_or_default(),
                state["action"].as_str().unwrap_or_default()
            )
        },
    };
    let start = tokio::time::timeout(std::time::Duration::from_secs(30), waker.wake(pool, wake));
    let outcome = start.await.unwrap_or_else(|_| Err("wake timeout".into()));

    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('delegation_wake'), hashtext($1))")
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE audit_logs SET detail=detail-'wake_lease'-'wake_lease_until'
         WHERE id=$1 AND detail->>'wake_lease'=$2",
    )
    .bind(id)
    .bind(&lease)
    .execute(&mut *tx)
    .await?;
    let mut rejected = false;
    match outcome {
        Ok(WakeOutcome::TargetUnavailable) => rejected = true,
        Ok(WakeOutcome::Submitted) => {}
        Err(error) => warn_deferred(&mut *tx, id, state, "wake_error", &error).await?,
    }
    let accepted = sqlx::query_scalar::<_, bool>(confirmed)
        .bind(&key)
        .fetch_one(&mut *tx)
        .await?
        || !provider.is_empty()
            && crate::services::turn_orchestrator::waiting_origin(
                provider,
                origin.requester_channel,
                &key,
            )
            .map_err(anyhow::Error::msg)?
            .is_some();
    if accepted || rejected {
        sqlx::query(
            "UPDATE audit_logs SET detail=detail-'wake_error'-'wake_after' || jsonb_build_object($3::text,true)
             WHERE id=$1 AND (detail ? 'late')=$2",
        )
        .bind(id)
        .bind(late)
        .bind(if accepted { "woken" } else { "wake_rejected" })
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    guard.disarm();
    Ok(())
}

fn user_input(events: &Value) -> bool {
    events
        .as_array()
        .is_some_and(|es| es.iter().any(|e| e["kind"] == "user"))
}

fn wake_key(id: &str) -> String {
    format!("dlg-wake:{}", hex::encode(Sha256::digest(id)))
}

async fn children(pool: &PgPool, turn: &OriginReceipt, agent: &str) -> anyhow::Result<Vec<Value>> {
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT a.entity_id,a.detail FROM audit_logs a
         WHERE a.entity_type='delegation_target' AND a.actor='agent-handoff'
           AND a.detail->>'requester_agent'=$1 AND a.detail->>'requester_channel'=$2
           AND a.detail->>'requester_provider'=$3 AND a.detail ? 'original'
           AND (a.detail->>'parent_turn_id'=$4 OR
                ($5 AND COALESCE(a.detail->>'parent_turn_id','')='' AND EXISTS (
                    SELECT FROM (SELECT started_at, finished_at FROM turns WHERE turn_id=$4
                        UNION ALL SELECT started_at, finished_at FROM turns_archive WHERE turn_id=$4) t
                    WHERE a.timestamp BETWEEN t.started_at AND t.finished_at)))
           AND NOT EXISTS (SELECT FROM audit_logs f WHERE f.entity_type=a.entity_type
                AND f.entity_id=a.entity_id AND f.id<a.id)")
        .bind(agent).bind(&turn.channel_id).bind(&turn.provider).bind(&turn.turn_id)
        .bind(turn.turn_id.starts_with("claude-run:")).fetch_all(pool).await?;
    let mut children = Vec::new();
    for (key, state) in rows {
        let Some(raw) = state["original"].as_str() else {
            continue;
        };
        if let Some(child) = recorded_delegation(pool, raw)
            .await
            .map_err(anyhow::Error::msg)?
            && child.channel.is_some()
            && child.origin.reference() == key
            && child.origin.id() == raw
            && child.requester_agent.as_deref() == Some(agent)
            && child.origin.requester_channel.to_string() == turn.channel_id
        {
            children.push(state);
        }
    }
    Ok(children)
}

type Followup = (String, Value, bool, chrono::DateTime<chrono::Utc>);

#[derive(Default)]
struct Work {
    mixed: bool,
    partial: bool,
    waiting: bool,
    evidence: bool,
    replies: std::collections::HashSet<String>,
}

impl Work {
    fn close(jobs: &mut Vec<&Value>, events: &Value) -> bool {
        let before = jobs.len();
        for end in events.as_array().into_iter().flatten().filter(|e| {
            e["kind"] == "task" && matches!(e["status"].as_str(), Some("completed" | "stopped"))
        }) {
            let mut matching = jobs.iter().enumerate().filter(|(_, job)| {
                let same = |field: &str| {
                    job[field].is_null() || end[field].is_null() || job[field] == end[field]
                };
                same("execution_id")
                    && same("span_id")
                    && same("task_id")
                    && (!end["span_id"].is_null()
                        || (!end["task_id"].is_null() && end["task_id"] == job["task_id"]))
            });
            if let (Some((i, _)), None) = (matching.next(), matching.next()) {
                jobs.remove(i);
            }
        }
        before != jobs.len()
    }

    async fn jobs(
        &mut self,
        pool: &PgPool,
        turn: &OriginReceipt,
        agent: &str,
        events: &Value,
    ) -> anyhow::Result<Vec<Followup>> {
        use crate::db::dispatched_sessions::hosted_execution::{
            HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
        };
        use crate::domain::outbound::key::{outbound_fingerprint, outbound_full_fingerprint};
        let roots = events.as_array().into_iter().flatten().filter(|e| {
            e["parent_span_id"].is_null()
                && e["span_id"].as_str().is_some_and(|s| !s.trim().is_empty())
        });
        let tasks = roots
            .clone()
            .filter(|e| e["kind"] == "task" && e["status"] == "running");
        let legacy = roots.filter(|e| {
            turn.provider.as_deref() == Some("claude")
                && e["kind"] == "tool_use"
                && (e["status"].is_null() || e["status"] == "running")
                && e["content"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .is_some_and(|v| v["run_in_background"] == true)
        });
        let mut seen = std::collections::HashSet::new();
        let mut jobs = tasks
            .chain(legacy)
            .filter(|job| seen.insert(job["span_id"].as_str().unwrap_or_default().to_owned()))
            .collect::<Vec<_>>();
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        self.evidence = true;
        let (key, cleared): (Option<String>, bool) = sqlx::query_as(
            "SELECT t.session_key, EXISTS(SELECT FROM channel_session_clear_boundaries c
              WHERE c.channel_id=t.channel_id AND t.id<=c.cleared_through_id AND t.created_at<=c.cleared_at)
             FROM (SELECT session_key,id,channel_id,created_at FROM transcript_records WHERE turn_id=$1
              UNION ALL SELECT session_key,id,channel_id,created_at FROM archived_transcript_records WHERE turn_id=$1) t LIMIT 1")
            .bind(&turn.turn_id).fetch_one(pool).await?;
        let mut linked = Vec::new();
        if turn.provider.as_deref() == Some("codex") {
            let fingerprint = |e: &Value| {
                format!(
                    "tool:{}",
                    outbound_fingerprint(&[e["span_id"].as_str().unwrap_or_default()])
                )
            };
            let ids: Vec<_> = jobs.iter().map(|e| fingerprint(e)).collect();
            let done: Vec<String> = sqlx::query_scalar(
                "SELECT event_key FROM task_notification_card_state
                WHERE channel_id=$1 AND provider='codex' AND event_key=ANY($2)",
            )
            .bind(turn.channel_id.parse::<i64>()?)
            .bind(ids)
            .fetch_all(pool)
            .await?;
            jobs.retain(|e| !done.contains(&fingerprint(e)));
        } else {
            Self::close(&mut jobs, events);
            if jobs.is_empty() {
                return Ok(linked);
            }
            let keys: Vec<_> = jobs
                .iter()
                .flat_map(|e| [e["span_id"].as_str(), e["task_id"].as_str()])
                .flatten()
                .map(str::to_owned)
                .collect();
            let rows: Vec<Followup> = sqlx::query_as(
                "WITH records AS (
                 SELECT turn_id,events_json,user_message,created_at,id,agent_id FROM transcript_records
                  WHERE session_key=$1 AND channel_id=$2 AND provider='claude'
                 UNION ALL SELECT turn_id,events_json,user_message,created_at,id,agent_id FROM archived_transcript_records
                  WHERE session_key=$1 AND channel_id=$2 AND provider='claude')
                 SELECT t.turn_id,t.events_json,t.user_message<>'',COALESCE(u.finished_at,t.created_at)
                 FROM records t LEFT JOIN turns u USING(turn_id)
                 WHERE (t.agent_id IS NULL OR t.agent_id=$3) AND t.turn_id<>$4
                 AND EXISTS(SELECT FROM jsonb_array_elements(t.events_json) e WHERE e->>'kind'='task'
                   AND e->>'status' IN ('completed','stopped')
                   AND (e->>'span_id'=ANY($5) OR e->>'task_id'=ANY($5)))
                 ORDER BY 4,t.id")
                .bind(&key).bind(&turn.channel_id).bind(agent).bind(&turn.turn_id).bind(keys)
                .fetch_all(pool).await?;
            for row in rows {
                if Self::close(&mut jobs, &row.1) {
                    if row.2 || user_input(&row.1) || !row.0.starts_with("claude-run:") {
                        self.mixed = true
                    } else {
                        linked.push(row)
                    }
                }
            }
        }
        if !jobs.is_empty() {
            let mut lost = cleared;
            if !lost
                && let Some(key) = key
                && let HostedLookup::Found(row) =
                    load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(&key)).await
                && let HostedRecord::Known(record) = row.record
                && record.owner.channel_id == turn.channel_id
                && Some(&record.owner.provider) == turn.provider.as_ref()
            {
                let current = outbound_full_fingerprint(&[&record.execution_nonce]);
                let before = jobs.len();
                jobs.retain(|job| {
                    !job["execution_id"]
                        .as_str()
                        .is_some_and(|id| match record.state {
                            HostedState::Retired => id == current,
                            HostedState::Bound => id != current,
                            HostedState::Pending => false,
                        })
                });
                self.partial |= before != jobs.len();
                lost = jobs.is_empty();
            }
            self.partial |= lost;
            self.waiting |= !lost;
        }
        Ok(linked)
    }
}

async fn finish(
    pool: &PgPool,
    origin: &DelegationOrigin,
    worker: u64,
    state: &Value,
    root: OriginReceipt,
) -> anyhow::Result<Option<Value>> {
    let agent = &origin.worker_agent;
    let channels = [worker.to_string()];
    let completed = root.terminal_outcome == "completed";
    let mut work = Work {
        mixed: state["mixed"] == true || other_input(origin, &root.consumed_origin_ids),
        ..Default::default()
    };
    let mut turns = vec![(root, None)];
    let mut seen = std::collections::HashSet::new();
    let mut last = None;
    let mut missing = false;
    let mut at = i64::MIN;
    while let Some((turn, loaded)) = turns.pop() {
        if !seen.insert(turn.turn_id.clone()) {
            continue;
        }
        let events = match loaded {
            Some(events) => Ok(events),
            None => transcript_events(pool, &turn, agent)
                .await
                .map_err(anyhow::Error::msg)?,
        };
        let mut result = details_from_events(&turn, &events).map_err(anyhow::Error::msg)?;
        if result.summary.is_none() {
            result.summary = turn.retained_reason.clone();
        }
        if (turn.terminal_outcome == "completed" || seen.len() == 1)
            && awaits_record(&turn, &result)
        {
            return Ok(Some(Value::Null));
        }
        missing |= turn.terminal_outcome == "completed"
            && result.answer_absence == Some(AnswerAbsenceReason::RecordMissing);
        work.partial |= result.answer_absence == Some(AnswerAbsenceReason::RecordMismatch);
        let select = || {
            let stamp = turn.terminal_confirmed_at.timestamp_micros();
            if stamp >= at {
                at = stamp;
                last = Some(result);
            }
        };
        work.mixed |= events.as_ref().is_ok_and(user_input);
        if turn.terminal_outcome != "completed" {
            select();
            work.partial |= seen.len() > 1;
            continue;
        }
        let events = events.unwrap_or_default();
        let next = work.jobs(pool, &turn, agent, &events).await?;
        let mut replies = Vec::new();
        for child in children(pool, &turn, agent).await? {
            work.evidence = true;
            if child["done"].is_null() {
                work.waiting = true;
                continue;
            }
            work.mixed |= child["mixed"] == true;
            if child["wake_rejected"] == true {
                work.partial = true;
                continue;
            }
            if child["silent"] != true
                && let Some(raw) = child["original"].as_str()
            {
                let key = wake_key(raw);
                if work.replies.insert(key.clone()) {
                    replies.push(key);
                }
            }
        }
        if next.is_empty() && replies.is_empty() {
            select();
        }
        for key in replies {
            let receipt = find_agent_input_receipt(pool, &key, agent, &channels).await?;
            let Some(reply) =
                receipt.filter(|r| r.provider == turn.provider && r.channel_id == turn.channel_id)
            else {
                work.waiting = true;
                continue;
            };
            work.mixed |= reply
                .consumed_origin_ids
                .iter()
                .any(|id| !work.replies.contains(id));
            turns.push((reply, None));
        }
        for (id, events, _, finished) in next.into_iter().rev() {
            let followup = OriginReceipt {
                turn_id: id,
                terminal_confirmed_at: finished,
                ..turn.clone()
            };
            turns.push((followup, Some(events)));
        }
    }
    if state["phase"] == "waiting" && !work.evidence {
        if missing {
            return Ok(None);
        }
        work.partial = true;
    }
    if work.waiting {
        let mut waiting = json!({"phase":"waiting"});
        if work.mixed {
            waiting["mixed"] = json!(true);
            waiting["preview"] = json!("");
        }
        return Ok(Some(waiting));
    }
    let Some(result) = last else { return Ok(None) };
    missing |= completed && result.answer_absence == Some(AnswerAbsenceReason::ResultMissing);
    let at = if state["phase"] == "waiting" || seen.len() > 1 {
        chrono::Utc::now().timestamp()
    } else {
        at / 1_000_000
    };
    let hidden = work.mixed || work.partial || missing;
    let text = if hidden {
        ""
    } else {
        result.summary.as_deref().unwrap_or_default()
    };
    let phase = if hidden { "partial" } else { result.status };
    let body = masked_text(text.trim());
    let mut done = json!({"done":at,"phase":phase,"preview":preview(&body),"overdue":false});
    if completed && !hidden && result.status != "retained" {
        done["progress_step"] = json!(RequestStage::Processed as i64);
    }
    if !body.is_empty() && done["preview"] != body {
        let (result, clipped) = clip(&body, CARD_TEXT_LIMIT);
        done["result"] = json!(result);
        if clipped {
            done["result_clipped"] = json!(true);
        }
    } else if body.is_empty()
        && !hidden
        && !result.declared
        && matches!(phase, "failed" | "cancelled")
    {
        done["preview"] = json!(state["preview"].as_str().unwrap_or_default());
    }
    if work.mixed {
        done["mixed"] = json!(true)
    } else if missing && !work.partial {
        done["missing"] = json!(true)
    } else if !hidden && let Some(action) = result.next_human_action {
        done["action"] = json!(clip(&masked_text(&action), CARD_TEXT_LIMIT).0)
    }
    if !state["done"].is_null() {
        if state["missing"] != true || text.is_empty() || missing {
            return Ok(None);
        }
        done["late"] = json!(true);
        done["woken"] = json!(false);
    }
    Ok(Some(done))
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(i64)]
pub enum RequestStage {
    Posted = 1,
    Queued,
    Received,
    Read,
    Processed,
}

impl RequestStage {
    fn from_number(number: i64) -> Option<Self> {
        Some(match number {
            1 => Self::Posted,
            2 => Self::Queued,
            3 => Self::Received,
            4 => Self::Read,
            5 => Self::Processed,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Posted => "전달 중",
            Self::Queued => "대기 중",
            Self::Received => "전달됨",
            Self::Read => "진행 중",
            Self::Processed => "완료",
        }
    }

    fn advice(self) -> &'static str {
        match self {
            Self::Posted => "담당 세션에 전달하고 있어요.",
            Self::Queued => "앞 일이 끝나면 전달돼요.",
            Self::Received => "담당 세션이 글을 받았어요.",
            Self::Read => "담당 세션이 글을 처리하고 있어요.",
            Self::Processed => "따로 하실 일은 없어요.",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Posted => "posted",
            Self::Queued => "queued",
            Self::Received => "received",
            Self::Read => "read",
            Self::Processed => "processed",
        }
    }
}

pub fn request_stage(state: &Value) -> Option<RequestStage> {
    let saved = RequestStage::from_number(state["progress_step"].as_i64().unwrap_or_default());
    let posted = (!state["card"]["id"].is_null()).then_some(RequestStage::Posted);
    let finished = (!state["done"].is_null()
        && state["phase"] == "success"
        && state["missing"] != true
        && state["mixed"] != true)
        .then_some(RequestStage::Processed);
    saved.max(posted).max(finished)
}

pub fn request_stage_label(state: &Value) -> &'static str {
    request_stage(state).map_or("확인 중", RequestStage::label)
}

async fn advance_stage(
    pool: &PgPool,
    key: &str,
    worker: u64,
    stage: RequestStage,
) -> Result<bool, String> {
    sqlx::query("WITH changed AS (
        UPDATE audit_logs SET detail=detail || jsonb_build_object('progress_step',$3::bigint,'dirty',true)
        WHERE id=(SELECT id FROM audit_logs WHERE entity_type='delegation_target' AND entity_id=$1 ORDER BY id LIMIT 1)
          AND action=$2 AND COALESCE((detail->>'progress_step')::bigint,0)<$3
        RETURNING id) SELECT pg_notify('adk_delegation_result','') FROM changed")
        .bind(key).bind(format!("{TARGET_PREFIX}{worker}")).bind(stage as i64)
        .fetch_optional(pool).await.map(|r|r.is_some()).map_err(|e|e.to_string())
}

pub async fn observe_request_stage(
    pool: &PgPool,
    inputs: &[String],
    channel: u64,
    stage: RequestStage,
) {
    for raw in delegations_of(inputs) {
        let Ok(Some(d)) = recorded_delegation(pool, raw).await else {
            continue;
        };
        let key = d.origin.reference();
        let Some(target) = d.channel else { continue };
        if !inputs.contains(&key)
            || channel != target.id
                && !d
                    .channels(pool)
                    .await
                    .is_ok_and(|cs| cs.iter().any(|c| c.channel_id == channel))
        {
            continue;
        }
        if let Err(error) = advance_stage(pool, &key, target.id, stage).await {
            tracing::warn!(%error,"delegation stage unavailable");
        }
    }
}

async fn observe_queued_stage(
    pool: &PgPool,
    d: &RecordedDelegation,
) -> Result<Option<RequestStage>, String> {
    let Some(target) = d.channel else {
        return Ok(None);
    };
    let channels = d.channels(pool).await?;
    let key = d.origin.reference();
    let result = lookup(pool, &d.origin.worker_agent, &key, &channels).await?;
    let Some(stage) = super::input_result::observed_request_stage(result.as_ref()) else {
        return Ok(None);
    };
    Ok(advance_stage(pool, &key, target.id, stage)
        .await?
        .then_some(stage))
}

pub async fn request_progress(
    pool: &PgPool,
    agent: &str,
    origin_id: &str,
) -> Result<Option<Value>, String> {
    let Some(d) = recorded_delegation(pool, origin_id)
        .await?
        .filter(|d| d.origin.worker_agent == agent && d.channel.is_some())
    else {
        return Ok(None);
    };
    if let Err(error) = observe_queued_stage(pool, &d).await {
        tracing::debug!(%error,"delegation stage not confirmed");
    }
    let state: Value = sqlx::query_scalar("SELECT detail FROM audit_logs WHERE entity_type='delegation_target' AND entity_id=$1 ORDER BY id LIMIT 1")
        .bind(d.origin.reference()).fetch_one(pool).await.map_err(|e|e.to_string())?;
    let label = if state["done"].is_null() {
        request_stage_label(&state)
    } else {
        card_status(&state).0
    };
    Ok(Some(
        json!({"stage":request_stage(&state).map(RequestStage::key),
        "label":label,"disposition":state["phase"],
        "overdue":state["overdue"]==true,
        "user_stopped":!state["user_stopped_at"].is_null() && state["user_released_at"].is_null()}),
    ))
}

pub fn card_status(state: &Value) -> (&'static str, &'static str, &'static str) {
    let quiet = "따로 하실 일은 없어요.";
    let check = "작업 내용을 확인해 주세요.";
    match state["phase"].as_str() {
        _ if state["done"].is_null() && state["hold"] == true => {
            ("이관 대기", "실패", "앞선 작업이 멈췄는지 확인해 주세요.")
        }
        _ if state["mixed"] == true && !state["done"].is_null() => ("답변 확인", "멈춤", check),
        Some("partial") => ("일부 완료", "멈춤", "남은 작업을 확인해 주세요."),
        Some("success") => ("결과 전달", "완료", quiet),
        Some("cancelled") if request_stage(state) < Some(RequestStage::Received) => {
            ("시작 전에 취소", "멈춤", quiet)
        }
        Some("cancelled") => ("중단", "멈춤", quiet),
        Some("retained") => ("보관", "멈춤", "보관한 글을 확인해 주세요."),
        _ if state["done"].is_null() && state["overdue"] == true => ("확인 기한 경과", "대기", ""),
        Some("waiting") => ("작업 대기", "대기", quiet),
        Some(_) => ("실패", "실패", check),
        None => (
            request_stage_label(state),
            "진행 중",
            request_stage(state).map_or("전달 여부를 확인하고 있어요.", RequestStage::advice),
        ),
    }
}

async fn check_delegations(
    pool: &PgPool,
    waker: Option<&dyn RequesterWaker>,
    mut report: impl FnMut(DelegationOrigin, u64, Value),
) -> anyhow::Result<(usize, bool)> {
    let rows: Vec<(String, Value, i64, i64, bool)> = sqlx::query_as(
        "SELECT DISTINCT ON (entity_id) entity_id,
         detail || jsonb_build_object('start',extract(epoch FROM timestamp)::bigint),
         (extract(epoch FROM clock_timestamp())*1000)::bigint,
         (extract(epoch FROM timestamp)*1000)::bigint,
         COALESCE(o.status='active' AND o.owner_instance_id=$1,true) AND wake.due
         FROM audit_logs a LEFT JOIN LATERAL (
           SELECT status, owner_instance_id FROM intake_session_owners
           WHERE provider=a.detail->>'requester_provider' AND raw_channel_id=a.detail->>'requester_channel'
           ORDER BY generation DESC LIMIT 1
         ) o ON true CROSS JOIN LATERAL (
           SELECT NOT detail ? 'wake_rejected'
             AND COALESCE((detail->>'wake_after')::bigint,0)<=extract(epoch FROM now())
             AND COALESCE((detail->>'wake_lease_until')::bigint,0)<=floor(extract(epoch FROM clock_timestamp()))::bigint AS due
         ) wake WHERE entity_type='delegation_target' AND detail ? 'original'
          AND NOT EXISTS (SELECT FROM audit_logs first WHERE first.entity_type=a.entity_type
              AND first.entity_id=a.entity_id AND first.id<a.id)
          AND (NOT detail ? 'done' OR (detail ? 'card' AND detail ? 'dirty')
               OR (timestamp > now()-interval '7 days' AND detail->>'missing'='true' AND NOT detail ? 'late')
               OR (wake.due AND COALESCE(o.status='active',true) AND detail->>'woken' IS DISTINCT FROM 'true' AND detail->>'silent'='false'))
          AND (o.status IS DISTINCT FROM 'active' OR o.owner_instance_id=$1)
          AND NOT EXISTS (SELECT FROM global_stop) ORDER BY entity_id,id")
        .bind(crate::services::cluster::node_registry::resolve_self_instance_id_without_config()).fetch_all(pool).await?;
    let (mut count, mut pending) = (0, false);
    for (key, mut state, now, started, can_wake) in rows {
        let Some(d) = recorded_delegation(pool, state["original"].as_str().unwrap_or_default())
            .await
            .map_err(anyhow::Error::msg)?
        else {
            continue;
        };
        let Some(target) = d.channel.filter(|_| d.origin.reference() == key) else {
            continue;
        };
        let worker = target.id;
        if state["done"].is_null() && request_stage(&state) < Some(RequestStage::Read) {
            match observe_queued_stage(pool, &d).await {
                Ok(Some(stage)) => {
                    state["progress_step"] = json!(stage as i64);
                    state["dirty"] = json!(true);
                }
                Ok(None) => {}
                Err(error) => tracing::debug!(%error,"delegation stage not confirmed"),
            }
        }
        let origin = d.origin;
        if state["done"].is_null()
            || state["missing"] == true
                && state["phase"] == "partial"
                && state["late"] != true
                && state["preview"] == ""
        {
            let root =
                find_agent_input_receipt(pool, &key, &origin.worker_agent, &[worker.to_string()])
                    .await?;
            let outcome = match &root {
                Some(turn) => finish(pool, &origin, worker, &state, turn.clone()).await?,
                None => None,
            };
            let awaiting_record = outcome == Some(Value::Null);
            pending |= awaiting_record;
            let mut update = outcome.unwrap_or_default();
            if !awaiting_record
                && (update["done"].is_null() || update["missing"] == true)
                && let Some(at) = state["next_check_at_ms"].as_i64()
            {
                let sent = state["overdue_count"].as_u64();
                if at > now && sent.is_none() {
                    update["overdue_count"] = json!(0);
                } else if at <= now {
                    update["overdue"] = json!(true);
                    if state["silent"] != true
                        && let Some(sent @ 0..=2) = sent
                        && state["overdue_after_ms"].as_i64().unwrap_or(at) <= now
                    {
                        let missing = state["missing"] == true || update["missing"] == true;
                        let reason =
                            overdue_reason(pool, &origin, target, &state, root.as_ref(), missing)
                                .await?;
                        update["overdue_reason"] = json!(reason);
                        if reason.is_some() {
                            update["overdue_count"] = json!(sent + 1);
                            update["overdue_after_ms"] = json!(now + (at - started).max(1));
                        }
                    }
                }
            }
            if let Value::Object(fields) = &update
                && fields.iter().any(|(k, v)| state[k] != *v)
            {
                use crate::services::message_outbox::{
                    OutboxMessage,
                    enqueue_outbox_pg_returning_id_with_persistent_dedupe_on_tx as enqueue,
                };
                let mut tx = pool.begin().await?;
                if !change(&mut *tx, &key, update.clone())
                    .await
                    .map_err(anyhow::Error::msg)?
                {
                    continue;
                }
                if let Some(reason) = update["overdue_reason"].as_str() {
                    let ordinal = &update["overdue_count"];
                    let reason_code = format!("overdue:{}:{ordinal}", wake_key(&origin.id()));
                    let title = state["title"].as_str().unwrap_or_default();
                    let content =
                        format!("위임 기한 경과 ({ordinal}/3) · {reason}\n{title} <#{worker}>");
                    enqueue(
                        &mut tx,
                        OutboxMessage {
                            target: &format!("channel:{}", origin.requester_channel),
                            content: &content,
                            bot: state["requester_provider"].as_str().unwrap_or_default(),
                            source: "system",
                            reason_code: Some(&reason_code),
                            session_key: None,
                        },
                    )
                    .await?;
                }
                tx.commit().await?;
                for (field, value) in fields {
                    state[field] = value.clone()
                }
                state["dirty"] = json!(true);
                count += 1;
            }
        }
        let Some(waker) = waker else { continue };
        let mut publish = || {
            if can_wake
                && !state["done"].is_null()
                && state["silent"] != true
                && state["woken"] != true
            {
                report(origin.clone(), worker, state.clone());
            }
        };
        if state["dirty"] != true || state["card"].is_null() {
            publish();
            continue;
        }
        let status = (
            card_status(&state),
            request_stage_label(&state),
            &state["done"],
            &state["overdue"],
            &state["user_stopped_at"],
            &state["user_released_at"],
        );
        let preview = if state["card"]["voice_room"].is_u64() {
            ""
        } else {
            state["preview"].as_str().unwrap_or_default()
        };
        let prefix = hex::encode(Sha256::digest(serde_json::to_vec(&status)?));
        let shown = format!(
            "{prefix}:{}",
            hex::encode(Sha256::digest(preview.as_bytes()))
        );
        let unchanged =
            state["done"].is_null() && state["shown"] == shown && state["edit_error"].is_null();
        if !unchanged
            && state["shown"]
                .as_str()
                .is_some_and(|previous| previous.starts_with(&prefix))
            && state["last"].as_i64().is_some_and(|at| at + 10000 > now)
        {
            pending = true;
            continue;
        }
        let delivery = &[
            "woken",
            "wake_error",
            "wake_after",
            "wake_rejected",
            "wake_lease",
            "wake_lease_until",
            "edit_lease",
            "edit_lease_until",
        ][..];
        let current: Option<i64> = if unchanged {
            sqlx::query_scalar(
                "UPDATE audit_logs SET detail=detail-'dirty'-'edit_error'
                 WHERE id=(SELECT id FROM audit_logs WHERE entity_type='delegation_target'
                   AND entity_id=$1 ORDER BY id LIMIT 1)
                   AND detail-$3::text[]=$2::jsonb-'start'-$3::text[]
                 RETURNING id",
            )
            .bind(&key)
            .bind(&state)
            .bind(delivery)
            .fetch_optional(pool)
            .await?
        } else {
            let lease = uuid::Uuid::new_v4().simple().to_string();
            let claimed: Option<i64> = sqlx::query_scalar(
                "UPDATE audit_logs SET detail=detail || jsonb_build_object(
                    'edit_lease',$4::text,
                    'edit_lease_until',ceil(extract(epoch FROM clock_timestamp()))::bigint+$5)
                 WHERE id=(SELECT id FROM audit_logs WHERE entity_type='delegation_target'
                   AND entity_id=$1 ORDER BY id LIMIT 1)
                   AND detail-$3::text[]=$2::jsonb-'start'-$3::text[]
                   AND COALESCE((detail->>'edit_lease_until')::bigint,0)<=floor(extract(epoch FROM clock_timestamp()))::bigint
                 RETURNING id",
            )
            .bind(&key)
            .bind(&state)
            .bind(delivery)
            .bind(&lease)
            .bind(NETWORK_LEASE_SECS)
            .fetch_optional(pool)
            .await?;
            if let Some(id) = claimed {
                let mut guard = DetailLeaseGuard::new(
                    pool.clone(),
                    id,
                    "edit_lease",
                    "edit_lease_until",
                    lease.clone(),
                );
                let edit = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    waker.edit(&origin, worker, &state),
                )
                .await
                .unwrap_or_else(|_| Err("edit timeout".into()));
                match edit {
                    Ok(()) => {
                        let mut tx = pool.begin().await?;
                        let still_dirty: Option<bool> = sqlx::query_scalar(
                            "UPDATE audit_logs SET detail=(CASE WHEN detail-$3::text[]=$2::jsonb-'start'-$3::text[]
                             THEN detail-'dirty'-'edit_error' ELSE detail END)
                             - 'edit_lease' - 'edit_lease_until'
                             || jsonb_build_object('shown',$4::text,'last',(extract(epoch FROM clock_timestamp())*1000)::bigint)
                             WHERE id=$1 AND detail->>'edit_lease'=$5
                             RETURNING detail ? 'dirty'",
                        )
                        .bind(id)
                        .bind(&state)
                        .bind(delivery)
                        .bind(&shown)
                        .bind(&lease)
                        .fetch_optional(&mut *tx)
                        .await?;
                        if still_dirty == Some(true) {
                            sqlx::query("SELECT pg_notify('adk_delegation_result','')")
                                .execute(&mut *tx)
                                .await?;
                            pending = true;
                        } else if still_dirty.is_none() {
                            pending = true;
                        }
                        tx.commit().await?;
                        guard.disarm();
                    }
                    Err(error) => {
                        let mut tx = pool.begin().await?;
                        sqlx::query(
                            "UPDATE audit_logs SET detail=detail-'edit_lease'-'edit_lease_until'
                             WHERE id=$1 AND detail->>'edit_lease'=$2",
                        )
                        .bind(id)
                        .bind(&lease)
                        .execute(&mut *tx)
                        .await?;
                        warn_deferred(&mut *tx, id, &state, "edit_error", &error).await?;
                        tx.commit().await?;
                        guard.disarm();
                        pending = true;
                    }
                }
                Some(id)
            } else {
                let active_lease: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM audit_logs WHERE entity_type='delegation_target'
                     AND entity_id=$1
                     AND COALESCE((detail->>'edit_lease_until')::bigint,0)>floor(extract(epoch FROM clock_timestamp()))::bigint)",
                )
                .bind(&key)
                .fetch_one(pool)
                .await?;
                if active_lease {
                    pending = true;
                }
                None
            }
        };
        if current.is_some() {
            publish()
        }
    }
    Ok((count, pending))
}

#[cfg(any(test, feature = "test-support"))]
pub async fn wake_overdue_delegations(
    pool: &PgPool,
    waker: Option<&dyn RequesterWaker>,
) -> Result<usize, String> {
    let mut reports = Vec::new();
    let (count, _) = check_delegations(pool, waker, |o, w, s| reports.push((o, w, s)))
        .await
        .map_err(|e| e.to_string())?;
    if let Some(waker) = waker {
        for (origin, worker, state) in reports {
            wake_requester(pool, waker, &origin, worker, &state)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(count)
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
    let mut tasks = tokio::task::JoinSet::new();
    let mut active = std::collections::HashMap::<_, tokio::task::AbortHandle>::new();
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(2));
    let mut cleanup_at = tokio::time::Instant::now();
    loop {
        if tokio::time::Instant::now() >= cleanup_at {
            if let Err(error) = crate::db::chat_cards::clear_finished_handoffs(&pool, None).await {
                tracing::warn!(%error,"delegation handoff cleanup deferred");
            }
            cleanup_at = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        }
        while let Some(result) = tasks.try_join_next() {
            if let Err(error) = result {
                tracing::warn!(%error,"delegation wake task lost");
            }
        }
        active.retain(|_, task| !task.is_finished());
        let send = |origin: DelegationOrigin, worker, state: Value| {
            let Some(waker) = waker.clone() else { return };
            let key = (origin.reference(), state["late"] == true);
            let std::collections::hash_map::Entry::Vacant(slot) = active.entry(key) else {
                return;
            };
            let (pool, slots) = (pool.clone(), slots.clone());
            slot.insert(tasks.spawn(async move {
                let _slot = slots.acquire().await;
                if let Err(error) = wake_requester(&pool, &*waker, &origin, worker, &state).await {
                    tracing::warn!(%error,"delegation wake pending");
                }
            }));
        };
        let pending = check_delegations(&pool, waker.as_deref(), send)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error,"delegation cards deferred");
                (0, true)
            })
            .1;
        let routine_pending = match waker.as_deref() {
            Some(waker) => waker.refresh_routine_cards(&pool).await.unwrap_or(true),
            None => false,
        };
        let next = if pending || routine_pending || !active.is_empty() {
            RECHECK_DELAY.min(fallback)
        } else {
            fallback
        };
        tokio::select! {
            Some(()) = wakeups.next() => {}
            () = tokio::time::sleep(next) => {}
        }
    }
}

#[cfg(test)]
#[path = "delegation_tests.rs"]
mod tests;

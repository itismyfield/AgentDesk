use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Transaction};

use super::input_result::{
    DelegatedChannel, InputResult, awaits_record, lookup, origin_channels, resolve_channel,
    start_metadata_with_delegation, start_metadata_with_origin, terminal_details,
};
use super::origin_metadata::{
    ORIGIN_PREFIX, REFERENCE_FIELD, REFERENCE_PREFIX, is_receipt_reference,
    metadata_receipt_origins,
};
use crate::config::Config;
use crate::db::postgres::shared_config;
use crate::domain::provider::ProviderKind;
use crate::services::channel_roles::config_projection::channel_owner;

pub mod thread_worker;

const NONCE_LEN: usize = 16;
const CUSTOM_ID_MAX: usize = 100;
const PUBLISH_WINDOW_HOURS: i32 = 24;

const RECHECK_DELAY: std::time::Duration = std::time::Duration::from_secs(5);
const LISTED_DAYS: i32 = 7;
const TARGET_AUDIT_TYPE: &str = "delegation_target";
const TARGET_PREFIX: &str = "channel=";
const TITLE_CHARS: usize = 40;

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
    pub requester_channel: u64,
    pub requester_provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_check_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_parent: Option<u64>,
}

impl DelegationTerms {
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

    fn reference(&self) -> String {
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
}

impl Click {
    pub fn custom_id(self, origin: &DelegationOrigin) -> String {
        format!("dlg-stop|{}", origin.reference())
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
    let origin = custom_id.strip_prefix("dlg-stop|")?;
    let origin = if is_receipt_reference(origin) {
        CardOrigin::Reference(origin.to_string())
    } else {
        CardOrigin::Minted(DelegationOrigin::parse(origin)?)
    };
    Some((Click::Stop, origin))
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
        channel: u64,
        thread_parent: Option<u64>,
    ) -> Self {
        let owner = channel_owner(config, channel, thread_parent).or(bot_owner);
        Self {
            owner,
            user,
            channel,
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
    _click: Click,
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
        Err(error) => return format!("상태를 읽지 못해 중단하지 않았습니다: {error}"),
    };
    let execution = state["execution_id"].as_str();
    let stoppable = match state["consumption"].as_str() {
        Some("accepted") => execution.is_none(),
        Some("consumed") => state["terminal"].is_null() && execution.is_some(),
        _ => false,
    };
    if !stoppable {
        return "중단할 실행이 없어요.".into();
    }
    let refused = |reason: &str| format!("중단 요청이 받아들여지지 않았습니다: {reason}");
    let answer = match control.stop(&origin.id()).await {
        Ok(answer) => answer,
        Err(error) => return refused(&error),
    };
    match answer["result"].as_str() {
        Some("stopped") => "⏹ 중단했습니다.".to_string(),
        Some("cancelled_before_start") => "⏹ 시작 전에 취소했습니다.".to_string(),
        Some("already_ended") => "이미 끝난 위임입니다.".to_string(),
        Some("unconfirmed") => {
            "⚠️ 중단을 요청했지만 끝났는지 확인하지 못했습니다. 잠시 뒤 다시 눌러 주세요.".into()
        }
        _ => refused(answer["reason"].as_str().unwrap_or("result_missing")),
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

pub struct RequesterWake {
    pub requester_agent: String,
    pub channel: u64,
    pub origin_id: String,
    pub prompt: String,
}

#[async_trait::async_trait]
pub trait RequesterWaker: Send + Sync {
    async fn edit(
        &self,
        origin: &DelegationOrigin,
        worker: u64,
        details: &Value,
    ) -> Result<(), String>;
    async fn wake(&self, pool: &PgPool, wake: RequesterWake) -> Result<(), String>;
}

fn recorded_target(action: &str) -> Option<u64> {
    action.strip_prefix(TARGET_PREFIX)?.parse().ok()
}

async fn change(pool: &PgPool, key: &str, patch: Value) -> Result<bool, String> {
    sqlx::query("WITH changed AS (
        UPDATE audit_logs SET detail=detail || $2::jsonb ||
            CASE WHEN $2 ? 'card' THEN '{}'::jsonb ELSE '{\"dirty\":true}'::jsonb END
        WHERE id=(SELECT id FROM audit_logs WHERE entity_type='delegation_target' AND entity_id=$1 ORDER BY id LIMIT 1)
          AND (NOT detail ? 'mixed' OR NOT $2 ? 'done' OR $2->>'preview'='')
          AND NOT detail @> $2::jsonb AND (NOT detail ? 'done' OR $2 ? 'card' OR $2 ? 'late')
          AND (NOT detail ? 'mixed' OR NOT $2 ? 'preview' OR $2 ? 'done')
          AND (NOT detail ? 'card' OR NOT $2 ? 'card')
        RETURNING id) SELECT pg_notify('adk_delegation_result','') FROM changed")
        .bind(key).bind(patch).fetch_optional(pool).await.map(|r|r.is_some()).map_err(|e| e.to_string())
}

fn preview(text: &str) -> String {
    let lines = text
        .lines()
        .filter(|s| !s.trim().is_empty())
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
            let preview = preview(answer);
            if preview.is_empty() {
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
    field: &str,
    error: &str,
) -> Result<(), sqlx::Error> {
    let changed = sqlx::query(
        "UPDATE audit_logs SET detail=detail || jsonb_build_object($2::text,$3::text)
         WHERE id=$1 AND detail->>($2::text) IS DISTINCT FROM $3",
    )
    .bind(id)
    .bind(field)
    .bind(hex::encode(Sha256::digest(error)))
    .execute(db)
    .await?;
    if changed.rows_affected() > 0 {
        tracing::warn!(%error, field, "delegation delivery deferred");
    }
    Ok(())
}

async fn wake_requester(
    pool: &PgPool,
    waker: &dyn RequesterWaker,
    origin: &DelegationOrigin,
    worker: u64,
    state: &Value,
) -> anyhow::Result<()> {
    let mut key = format!("dlg-wake:{}", hex::encode(Sha256::digest(origin.id())));
    if state["late"] == true {
        key.push_str(":late")
    }
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('delegation_wake'), hashtext($1))")
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    let provider = state["requester_provider"].as_str().unwrap_or_default();
    let pending: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM (SELECT id,detail FROM audit_logs WHERE entity_type='delegation_target'
            AND entity_id=$1 ORDER BY id LIMIT 1) a
         WHERE (detail ? 'late')=$2 AND detail->>'woken' IS DISTINCT FROM 'true'
         AND NOT EXISTS (SELECT FROM global_stop)
         AND COALESCE((SELECT status='active' AND owner_instance_id=$3 FROM intake_session_owners
           WHERE provider=a.detail->>'requester_provider' AND raw_channel_id=a.detail->>'requester_channel'
           ORDER BY generation DESC LIMIT 1 FOR SHARE),true)",
    )
    .bind(origin.reference())
    .bind(state["late"] == true)
    .bind(crate::services::cluster::node_registry::resolve_self_instance_id_without_config())
    .fetch_optional(&mut *tx)
    .await?;
    let Some(id) = pending else { return Ok(()) };
    let confirmed = "SELECT EXISTS(
         SELECT FROM turns WHERE consumed_origin_ids @> ARRAY[$1]::text[]
         UNION ALL SELECT FROM turns_archive WHERE consumed_origin_ids @> ARRAY[$1]::text[])";
    let seen = || sqlx::query_scalar::<_, bool>(confirmed).bind(&key);
    if !seen().fetch_one(&mut *tx).await? {
        let wake = RequesterWake {
            requester_agent: requester_agent(pool, &origin.id())
                .await
                .map_err(anyhow::Error::msg)?,
            channel: origin.requester_channel,
            origin_id: key.clone(),
            prompt: if state["mixed"] == true {
                format!("위임 결과를 <#{worker}>에서 직접 확인하도록 요청자에게 알려 주세요.")
            } else {
                format!(
                    "{} 위임 결과 ({}). 요청자에게 알려 주세요.\n{}\n{}",
                    short_text(&origin.id()),
                    state["phase"].as_str().unwrap_or_default(),
                    state["preview"].as_str().unwrap_or_default(),
                    state["action"].as_str().unwrap_or_default()
                )
            },
        };
        let start =
            tokio::time::timeout(std::time::Duration::from_secs(30), waker.wake(pool, wake));
        if let Err(error) = start.await.unwrap_or_else(|_| Err("wake timeout".into())) {
            warn_deferred(&mut *tx, id, "wake_error", &error).await?;
        }
    }
    if seen().fetch_one(&mut *tx).await?
        || !provider.is_empty()
            && crate::services::turn_orchestrator::waiting_origin(
                provider,
                origin.requester_channel,
                &key,
            )
            .map_err(anyhow::Error::msg)?
            .is_some()
    {
        sqlx::query(
            "UPDATE audit_logs SET detail=detail-'wake_error' || '{\"woken\":true}'::jsonb
             WHERE id=$1 AND (detail ? 'late')=$2",
        )
        .bind(id)
        .bind(state["late"] == true)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

fn user_input(events: &Value) -> bool {
    events
        .as_array()
        .is_some_and(|es| es.iter().any(|e| e["kind"] == "user"))
}

fn completed(events: &Value) -> impl Iterator<Item = &str> {
    events
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["kind"] == "task" && e["status"] == "completed")
        .filter_map(|e| e["span_id"].as_str())
}

async fn remaining(
    pool: &PgPool,
    worker: u64,
    turn: &str,
    agent: &str,
    events: &Value,
) -> anyhow::Result<(bool, Option<String>)> {
    let mut ids = std::collections::HashSet::new();
    let mut keys = Vec::new();
    for event in events.as_array().into_iter().flatten() {
        let Some(span) = event["span_id"].as_str().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        if event["kind"] == "tool_use"
            && event["parent_span_id"].is_null()
            && event["content"]
                .as_str()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .is_some_and(|v| v["run_in_background"] == true)
        {
            ids.insert(span.to_owned());
        }
        if event["kind"] == "task"
            && event["tool_name"] == "CommandExecution"
            && event["status"] == "running"
        {
            let digest = crate::domain::outbound::key::outbound_fingerprint(&[span]);
            keys.push(format!("tool:{digest}"));
        }
    }
    if !keys.is_empty() {
        keys.sort_unstable();
        keys.dedup();
        let ended: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT event_key) FROM task_notification_card_state
                WHERE channel_id=$1 AND provider='codex' AND event_key=ANY($2)",
        )
        .bind(worker as i64)
        .bind(&keys)
        .fetch_one(pool)
        .await?;
        if ended < keys.len() as i64 {
            return Ok((true, None));
        }
    }
    for span in completed(events) {
        ids.remove(span);
    }
    if ids.is_empty() {
        return Ok((false, None));
    }
    let later: Vec<(Value, bool)> = sqlx::query_as(
        "SELECT t.events_json,t.user_message <> '' FROM session_transcripts s
           JOIN session_transcripts t USING(session_key,channel_id,provider)
           WHERE s.turn_id=$1 AND t.provider='claude' AND starts_with(t.turn_id,'claude-run:')
           AND (t.agent_id IS NULL OR t.agent_id=$2)
           AND EXISTS (SELECT FROM jsonb_array_elements(t.events_json) e
                       WHERE e->>'kind'='task' AND e->>'span_id'=ANY($3))
           ORDER BY t.created_at,t.id",
    )
    .bind(turn)
    .bind(agent)
    .bind(ids.iter().cloned().collect::<Vec<_>>())
    .fetch_all(pool)
    .await?;
    for (next, human) in later {
        for span in completed(&next) {
            ids.remove(span);
        }
        if ids.is_empty() {
            let answer = crate::db::session_transcripts::headless_final_message("claude", &next)
                .ok()
                .filter(|_| !human && !user_input(&next))
                .map(|m| m.text.to_owned());
            return Ok((false, Some(answer.unwrap_or_default())));
        }
    }
    Ok((true, None))
}

async fn finish(
    pool: &PgPool,
    origin: &DelegationOrigin,
    worker: u64,
    state: &Value,
) -> anyhow::Result<Option<Value>> {
    let key = origin.reference();
    let Some(receipt) = crate::db::turns::find_agent_input_receipt(
        pool,
        &key,
        &origin.worker_agent,
        &[worker.to_string()],
    )
    .await?
    else {
        return Ok(None);
    };
    let result = terminal_details(pool, &receipt, &origin.worker_agent)
        .await
        .map_err(anyhow::Error::msg)?;
    if awaits_record(&receipt, &result) {
        return Ok(Some(Value::Null));
    }
    let events = super::input_result::transcript_events(pool, &receipt, &origin.worker_agent)
        .await
        .map_err(anyhow::Error::msg)?
        .unwrap_or_default();
    let mixed = state["mixed"] == true
        || other_input(origin, &receipt.consumed_origin_ids)
        || user_input(&events);
    let mut at = receipt.terminal_confirmed_at.timestamp();
    let (waiting, followup) = if receipt.terminal_outcome == "completed" && !mixed {
        let agent = &origin.worker_agent;
        remaining(pool, worker, &receipt.turn_id, agent, &events).await?
    } else {
        (false, None)
    };
    if waiting {
        return Ok(Some(json!({"phase":"waiting"})));
    }
    if state["phase"] == "waiting" || followup.is_some() {
        at = chrono::Utc::now().timestamp()
    }
    let answer = if mixed {
        ""
    } else {
        followup
            .as_deref()
            .or(result.summary.as_deref())
            .or(receipt.retained_reason.as_deref())
            .unwrap_or_default()
    };
    let preview = preview(answer);
    let phase = if mixed || followup.as_deref() == Some("") {
        "partial"
    } else if followup.is_some() {
        "success"
    } else {
        result.status
    };
    if !state["done"].is_null() {
        return Ok(
            (!preview.is_empty() && state["preview"] != preview && !mixed).then(
                || json!({"late":true,"woken":false,"phase":phase,"preview":preview,"done":at}),
            ),
        );
    }
    let mut done = json!({"done":at,"phase":phase,"preview":preview});
    if mixed || followup.as_deref() == Some("") {
        done["mixed"] = json!(true);
    } else if let Some(action) = result.next_human_action {
        done["action"] = json!(short_text(&action));
    }
    Ok(Some(done))
}

async fn check_delegations(
    pool: &PgPool,
    waker: Option<&dyn RequesterWaker>,
    mut report: impl FnMut(DelegationOrigin, u64, Value),
) -> anyhow::Result<(usize, bool)> {
    let rows:Vec<(String,String,Value,i64,bool)>=sqlx::query_as(
        "SELECT DISTINCT ON (entity_id) entity_id, action,
         detail || jsonb_build_object('start',extract(epoch FROM timestamp)::bigint),
         (extract(epoch FROM clock_timestamp())*1000)::bigint,
         COALESCE(o.status='active' AND o.owner_instance_id=$1,true)
         FROM audit_logs a LEFT JOIN LATERAL (
           SELECT status, owner_instance_id FROM intake_session_owners
           WHERE provider=a.detail->>'requester_provider' AND raw_channel_id=a.detail->>'requester_channel'
           ORDER BY generation DESC LIMIT 1
         ) o ON true WHERE entity_type='delegation_target' AND detail ? 'original'
          AND timestamp > now()-interval '7 days'
          AND NOT EXISTS (SELECT FROM audit_logs first WHERE first.entity_type=a.entity_type
              AND first.entity_id=a.entity_id AND first.id<a.id)
          AND (NOT detail ? 'done' OR (detail ? 'card' AND detail ? 'dirty')
               OR (detail->>'phase'='partial' AND detail->>'preview'='' AND NOT detail ? 'late' AND NOT detail ? 'mixed')
               OR (COALESCE(o.status='active',true) AND detail->>'woken' IS DISTINCT FROM 'true' AND detail->>'silent'='false'))
          AND (o.status IS DISTINCT FROM 'active' OR o.owner_instance_id=$1)
          AND NOT EXISTS (SELECT FROM global_stop) ORDER BY entity_id,id")
        .bind(crate::services::cluster::node_registry::resolve_self_instance_id_without_config()).fetch_all(pool).await?;
    let (mut count, mut pending) = (0, false);
    for (key, action, mut state, now, can_wake) in rows {
        let Some(worker) = recorded_target(&action) else {
            continue;
        };
        let Some(d) = recorded_delegation(pool, state["original"].as_str().unwrap_or_default())
            .await
            .map_err(anyhow::Error::msg)?
        else {
            continue;
        };
        let origin = d.origin;
        if origin.reference() != key {
            continue;
        }
        if state["done"].is_null()
            || state["mixed"] != true
                && state["phase"] == "partial"
                && state["late"] != true
                && state["preview"] == ""
        {
            let update = match finish(pool, &origin, worker, &state).await? {
                Some(Value::Null) => {
                    pending = true;
                    continue;
                }
                Some(done) => done,
                None if state["next_check_at_ms"]
                    .as_i64()
                    .is_some_and(|at| at <= now) =>
                {
                    json!({"overdue":true})
                }
                None => Value::Null,
            };
            if let Value::Object(fields) = &update
                && fields.iter().any(|(k, v)| state[k] != *v)
            {
                if !change(pool, &key, update.clone())
                    .await
                    .map_err(anyhow::Error::msg)?
                {
                    continue;
                }
                for (field, value) in fields {
                    state[field] = value.clone()
                }
                state["dirty"] = json!(true);
                count += 1;
            }
        }
        let Some(waker) = waker else { continue };
        if can_wake && !state["done"].is_null() && state["silent"] != true && state["woken"] != true
        {
            report(origin.clone(), worker, state.clone());
        }
        if state["dirty"] != true || state["card"].is_null() {
            continue;
        }
        if state["last"].as_i64().is_some_and(|at| at + 10000 > now) {
            pending = true;
            continue;
        }
        let lock =
            crate::db::postgres::PooledAdvisoryLock::acquire(pool, "delegation_edit", &key).await?;
        let select = "SELECT id FROM audit_logs WHERE entity_type='delegation_target'
            AND entity_id=$1 AND detail-'woken'-'wake_error'=$2::jsonb-'start'-'woken'-'wake_error' ORDER BY id LIMIT 1";
        let find = sqlx::query_scalar(select).bind(&key).bind(&state);
        let current: Option<i64> = find.fetch_optional(pool).await?;
        if let Some(id) = current {
            match waker.edit(&origin, worker, &state).await {
                Ok(()) => {
                    sqlx::query("UPDATE audit_logs SET detail=(CASE WHEN detail-'woken'-'wake_error'=$2::jsonb-'start'-'woken'-'wake_error'
                   THEN detail-'dirty'-'edit_error' ELSE detail END) || jsonb_build_object('last',(extract(epoch FROM clock_timestamp())*1000)::bigint) WHERE id=$1")
                   .bind(id).bind(&state).execute(pool).await?;
                }
                Err(error) => {
                    warn_deferred(pool, id, "edit_error", &error).await?;
                    pending = true
                }
            }
        }
        lock.unlock().await?;
    }
    Ok((count, pending))
}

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
    loop {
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
        let next = if pending || !active.is_empty() {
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

use super::{
    control::IdleClear,
    node::movement::{NODE_DELIVERIES, verify_family},
};
use crate::db::postgres::shared_config::{self, CHANNEL_CONTROL, Setting};
use crate::domain::ids::{ChannelId, UserId};
use crate::services::{
    chat::{
        SharedData,
        status::{ChannelClearError, HealthRegistry},
    },
    cluster::{
        intake_router_hook::owner_record::{self, OwnerIdentity},
        intake_worker_capabilities::direct_relay,
        readiness,
    },
    session_forwarding::{self as forward, ForwardCallerContext, ForwardResolution},
    turn_orchestrator::native_settlement::{IdleBlock, IdleFailure},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ChannelClearBody {
    pub reason: String,
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_family: Option<Vec<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discord_actor: Option<UserId>,
}

#[derive(Serialize, Deserialize)]
pub struct Reply(pub u16, pub Value, pub Option<String>);

impl Reply {
    fn error(status: u16, reason: &str) -> Self {
        Self(status, json!({"error":reason}), None)
    }
}

pub async fn receive(
    registry: &HealthRegistry,
    channel: ChannelId,
    body: &ChannelClearBody,
    actor: &str,
    operation: Option<Uuid>,
    local: Option<&str>,
    bot: Option<&str>,
) -> Reply {
    let provider = body.provider.as_deref();
    if let Some(ids) = &body.idle_family {
        let invalid = || Reply::error(409, "unverified idle clear");
        if ids.first() != Some(&channel.get()) || body.discord_actor.is_some() {
            return invalid();
        }
        let (Ok((io, shared)), Some(local)) =
            (registry.channel_runtime(channel, provider).await, local)
        else {
            return Reply::error(503, "health registry unavailable in this runtime");
        };
        if bot.is_some_and(|token| token != shared.token_hash) {
            return Reply::error(409, "owner");
        }
        let runtime = IdleClear(&io, &shared);
        let targets = match verify_family(runtime, ids, local).await {
            Ok(targets) => targets,
            Err(error) => {
                return error
                    .downcast::<IdleBlock>()
                    .map_or_else(|_| invalid(), |at| Reply(409, json!(at), None));
            }
        };
        let deliveries = targets.delivery_header();
        let result = targets
            .forwarded(runtime, actor, operation)
            .await
            .map_err(|e| IdleFailure::Blocked(e.at(channel.get())));
        return Reply(200, json!(result), result.is_ok().then_some(deliveries));
    }
    let reason = body.reason.trim().to_owned();
    let (actor, forwarded) = match (body.discord_actor, reason.as_str()) {
        (Some(user), "!clear") => (user.to_string(), Some("!clear")),
        (Some(user), "/clear") => (user.to_string(), Some("/clear")),
        (Some(_), _) => return Reply::error(400, "invalid clear command"),
        (None, _) => (actor.to_owned(), None),
    };
    let outcome = match registry
        .clear_channel(channel, provider, &actor, reason, forwarded, bot)
        .await
    {
        Ok(outcome) => outcome,
        Err(ChannelClearError::ProviderUnknown) => {
            return Reply::error(
                400,
                "channel has no provider binding; name one with provider",
            );
        }
        Err(ChannelClearError::Runtime(error)) => return Reply::error(503, &error),
    };
    let status = match (outcome.refused, outcome.cleared) {
        (true, _) => 409,
        (false, false) => 500,
        (false, true) => 200,
    };
    let mut body = json!(outcome);
    body["channel_id"] = json!(channel.to_string());
    Reply(status, body, None)
}

type Failure = &'static str;

#[derive(Serialize, Deserialize, PartialEq)]
struct Request {
    source: String,
    source_boot: String,
    target: String,
    target_boot: String,
    bot: String,
    channel: ChannelId,
    policy: u64,
    generation: (Option<i64>, i64),
    operation: Option<Uuid>,
    body: ChannelClearBody,
}

#[derive(Serialize, Deserialize)]
enum Phase {
    Pending,
    Claimed(Uuid),
    Finished(Reply),
    Expired,
}

#[derive(Serialize, Deserialize)]
struct Row {
    request: Request,
    phase: Phase,
}

impl Row {
    fn encode(&self) -> String {
        json!(self).to_string()
    }
}

async fn generation(
    pool: &PgPool,
    provider: &str,
    channel: ChannelId,
    policy: u64,
    target: &str,
    lock: bool,
) -> Result<(Option<i64>, i64), Failure> {
    let mut tx = pool.begin().await.map_err(|_| "owner")?;
    let id = OwnerIdentity::new(provider, &channel.to_string());
    let home = OwnerIdentity::new(provider, &policy.to_string());
    if lock {
        for key in std::iter::once(&home).chain((policy != channel.get()).then_some(&id)) {
            owner_record::custody::lock(&mut tx, key)
                .await
                .map_err(|_| "custody")?;
        }
    }
    let owner = owner_record::read_latest_owner_in_tx(&mut tx, &id)
        .await
        .map_err(|_| "owner")?;
    if let Some(row) = owner {
        return (row.status == "active" && row.owner_instance_id == target)
            .then_some((Some(row.generation), 0))
            .ok_or("owner");
    }
    let saved = crate::db::channel_home_preferences::read(&mut *tx, &home)
        .await
        .map_err(|_| "home")?;
    if let Some(node) = saved.as_ref().and_then(|h| h.home_instance_id.as_deref())
        && node != target
    {
        return Err("owner");
    }
    Ok((None, saved.map_or(0, |h| h.revision)))
}

fn online<'a>(nodes: &'a [Value], id: &str) -> Result<&'a Value, Failure> {
    nodes
        .iter()
        .find(|n| n["instance_id"] == id && n["status"] == "online")
        .ok_or("offline")
}

pub(super) async fn send(
    shared: &SharedData,
    target: &str,
    channel: ChannelId,
    body: ChannelClearBody,
    operation: Option<Uuid>,
    key: &str,
) -> Result<Reply, Failure> {
    use crate::services::session_host::surface_policy::{Relation, relation};
    let pool = shared.pg_pool.as_ref().ok_or("offline")?;
    let state = ForwardCallerContext::from_live_globals(Some(pool.clone()));
    let local = state.cluster_instance_id.as_deref().ok_or("owner")?;
    let nodes = super::node::choice::registry_nodes(Some(pool))
        .await
        .map_err(|_| "offline")?;
    let node = online(&nodes, target)?;
    let caps = &node["capabilities"];
    if !direct_relay(node) && caps["execution_readiness"]["os"] != "windows" {
        let ForwardResolution::Forward(peer) = forward::resolve_forward_target_from_nodes(
            &state,
            Some(target),
            Some(local),
            &nodes,
            "session_forwarding",
        )
        .await
        else {
            return Err("offline");
        };
        let path = format!("/api/channels/{channel}/clear");
        let mut request = forward::trusted_request(&state, &peer, reqwest::Method::POST, &path)
            .map_err(|_| "offline")?;
        if let Some(op) = operation {
            request = request.header("x-agentdesk-node-operation", op.to_string());
        }
        let response = request.json(&body).send().await.map_err(|_| "offline")?;
        let status = response.status().as_u16();
        let mut values = response.headers().get_all(NODE_DELIVERIES).iter();
        let deliveries = match (values.next(), values.next()) {
            (None, _) => None,
            (Some(value), None) => Some(value.to_str().unwrap_or_default().to_owned()),
            _ => Some(String::new()),
        };
        let value = response.json().await.map_err(|_| "invalid_reply")?;
        return Ok(Reply(status, value, deliveries));
    }
    let has =
        |list: &Value, item: &str| list.as_array().is_some_and(|a| a.iter().any(|v| v == item));
    if !direct_relay(node) || !has(&caps["intake_worker"]["features"], CHANNEL_CONTROL) {
        return Err("upgrade");
    }
    let provider = shared.provider.as_str();
    if !has(&caps["routing_owner"]["rest"], provider) {
        return Err("not_ready");
    }
    let policy = match relation(channel.get()) {
        Relation::Child { parent } => parent,
        Relation::NotChild => channel.get(),
        Relation::Unresolved => return Err("unresolved"),
    };
    let wait = body
        .idle_family
        .as_ref()
        .map_or(75, |ids| 15 + 6 * ids.len() as u64);
    let request = Request {
        source: local.into(),
        source_boot: readiness::boot_id(),
        target: target.into(),
        target_boot: caps["running_build"]["boot_id"]
            .as_str()
            .ok_or("not_ready")?
            .into(),
        channel,
        policy,
        generation: generation(pool, provider, channel, policy, target, false).await?,
        bot: shared.token_hash.clone(),
        operation,
        body,
    };
    let row = Row {
        request,
        phase: Phase::Pending,
    };
    let setting = Setting(CHANNEL_CONTROL, key);
    tokio::time::timeout(Duration::from_secs(wait), async {
        let raw = row.encode();
        let inserted = shared_config::post_control(pool, key, &raw)
            .await
            .map_err(|_| "unknown_result")?;
        if !inserted && operation.is_some() {
            return Err("duplicate");
        }
        let start = tokio::time::Instant::now();
        loop {
            let data = setting
                .read(pool)
                .await
                .ok()
                .flatten()
                .ok_or("unknown_result")?;
            let mut current: Row = serde_json::from_str(&data).map_err(|_| "invalid_reply")?;
            if current.request != row.request {
                return Err("duplicate");
            }
            match current.phase {
                Phase::Finished(reply) => return Ok(reply),
                Phase::Expired => return Err("expired"),
                Phase::Pending if start.elapsed() >= Duration::from_secs(10) => {
                    current.phase = Phase::Expired;
                    let expired = setting.exchange(pool, &data, &current.encode()).await;
                    if expired.map_err(|_| "unknown_result")? {
                        return Err("expired");
                    }
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
    .await
    .map_err(|_| "unknown_result")?
}

#[cfg(any(windows, test, feature = "test-support"))]
impl Request {
    async fn check(&self, pool: &PgPool, key: &str, provider: &str) -> Result<(), Failure> {
        if self.operation.is_some() != self.body.idle_family.is_some()
            || self.body.idle_family.is_some() == self.body.discord_actor.is_some()
        {
            return Err("invalid_request");
        }
        if generation(
            pool,
            provider,
            self.channel,
            self.policy,
            &self.target,
            self.operation.is_none(),
        )
        .await?
            != self.generation
        {
            return Err("owner");
        }
        let nodes = super::node::choice::registry_nodes(Some(pool))
            .await
            .map_err(|_| "offline")?;
        for (id, boot) in [
            (&self.source, &self.source_boot),
            (&self.target, &self.target_boot),
        ] {
            if online(&nodes, id)?["capabilities"]["running_build"]["boot_id"].as_str()
                != Some(boot.as_str())
            {
                return Err("restarted");
            }
        }
        if self.target_boot != readiness::boot_id() {
            return Err("restarted");
        }
        if !shared_config::control_fresh(pool, key)
            .await
            .map_err(|_| "expired")?
        {
            return Err("expired");
        }
        Ok(())
    }
}

#[cfg(any(windows, test, feature = "test-support"))]
pub async fn consume(
    shared: &SharedData,
    registry: &HealthRegistry,
    local: &str,
) -> anyhow::Result<()> {
    let Some(pool) = &shared.pg_pool else {
        return Ok(());
    };
    let provider = shared.provider.as_str();
    for (key, raw) in
        shared_config::pending_controls(pool, local, &shared.token_hash, provider).await?
    {
        let mut row: Row = serde_json::from_str(&raw)?;
        let setting = Setting(CHANNEL_CONTROL, &key);
        row.phase = Phase::Claimed(Uuid::new_v4());
        let claim = row.encode();
        let acquired = match setting.exchange(pool, &raw, &claim).await {
            Ok(changed) => changed,
            Err(_) => setting.read(pool).await?.as_deref() == Some(claim.as_str()),
        };
        if !acquired {
            continue;
        }
        let req = &row.request;
        let actor = format!("api:{}", req.source);
        let bot = Some(req.bot.as_str());
        let reply = match req.check(pool, &key, provider).await {
            Err(reason) => Reply::error(409, reason),
            Ok(()) => {
                receive(
                    registry,
                    req.channel,
                    &req.body,
                    &actor,
                    req.operation,
                    Some(local),
                    bot,
                )
                .await
            }
        };
        let Reply(status, body, _) = &reply;
        tracing::info!(%key,channel=%req.channel,status,reason=?body.get("error"),"channel control completed");
        row.phase = Phase::Finished(reply);
        setting.exchange(pool, &claim, &row.encode()).await?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) async fn listen(shared: std::sync::Arc<SharedData>) {
    use crate::services::chat::{
        agy_delivery::idle_scan_complete,
        pg_wakeup::{self, Topic},
    };
    let Some(pool) = &shared.pg_pool else { return };
    let mut wake = pg_wakeup::subscribe(pool, Topic::ChannelControl);
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    while !pool.is_closed()
        && !shared
            .restart
            .shutting_down
            .load(std::sync::atomic::Ordering::Acquire)
    {
        wake.begin_read();
        if super::control::WINDOWS_RELAY.get().is_some()
            && crate::config::runtime_root().is_some_and(|root| idle_scan_complete(&root))
            && let Some(registry) = shared.health_registry()
            && let Err(error) = consume(&shared, &registry, &local).await
        {
            tracing::warn!(%error,"channel control read failed");
        }
        tokio::select! {()=wake.changed()=>{},()=tokio::time::sleep(Duration::from_secs(4))=>{}}
    }
}

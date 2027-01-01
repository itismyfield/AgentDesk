pub mod receiver;

pub const NODE_DELIVERIES: &str = "x-agentdesk-node-deliveries";
pub const CLEAR_EVENT: &str = "x-agentdesk-clear-event";

fn discord_event(body: &ChannelClearBody, key: &str) -> Option<u64> {
    body.discord_actor?;
    key.split_once(':')?.0.parse().ok()
}

use crate::db::postgres::shared_config::{self, CHANNEL_CONTROL, Setting};
use crate::domain::ids::{ChannelId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::{
    cluster::{
        intake_router_hook::owner_record::{self, OwnerIdentity},
        intake_worker_capabilities::direct_relay,
        readiness,
    },
    session_forwarding::{self as forward, ForwardCallerContext, ForwardResolution},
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel: Option<(
        i64,
        crate::services::turn_orchestrator::native_settlement::MoveInput,
    )>,
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_family: Option<Vec<u64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discord_actor: Option<UserId>,
}

const LOGIN_CHECK: &str = "/node login";

impl ChannelClearBody {
    fn login_check(&self) -> bool {
        self.reason == LOGIN_CHECK
            && self.idle_family.as_deref() == Some(&[])
            && self.discord_actor.is_none()
    }
}

pub(super) fn local_node() -> String {
    crate::config::session_hosts::local_node().unwrap_or_else(
        crate::services::cluster::node_registry::resolve_self_instance_id_without_config,
    )
}

async fn local_login(kind: ProviderKind, channel: ChannelId) -> Option<bool> {
    use adk_runtime::services::{claude_command::ClaudeBinary, org_schema, platform};
    let probe = async {
        let (resolution, overlay) = tokio::task::spawn_blocking(move || {
            let overlay = org_schema::preview_channel_launch_overlay(&kind, channel).ok()?;
            let binary = match kind {
                ProviderKind::Claude => ClaudeBinary::resolve().ok()?.1,
                ProviderKind::Codex => platform::resolve_provider_binary("codex"),
                ProviderKind::Antigravity => platform::resolve_agy_binary(),
                ProviderKind::Unsupported(_) => return None,
            };
            Some((binary, overlay))
        })
        .await
        .ok()??;
        platform::binary_resolver::probe_provider_login_with_overlay(&resolution, Some(&overlay))
            .await
    };
    tokio::time::timeout(Duration::from_secs(4), probe)
        .await
        .ok()?
}

pub(super) async fn destination_login(
    pool: &PgPool,
    bot: &str,
    target: &str,
    provider: &ProviderKind,
    channel: ChannelId,
    operation: Uuid,
) -> Option<bool> {
    if local_node() == target {
        return local_login(provider.clone(), channel).await;
    }
    let body = ChannelClearBody {
        reason: LOGIN_CHECK.into(),
        cancel: None,
        provider: Some(provider.as_str().into()),
        idle_family: Some(Vec::new()),
        discord_actor: None,
    };
    let key = format!("{operation}:login");
    let request = send(pool, bot, target, channel, body, Some(operation), &key);
    let response = tokio::time::timeout(Duration::from_secs(7), request);
    match response.await.ok()?.ok()? {
        Reply(200, reply, _) => reply["logged_in"].as_bool(),
        _ => None,
    }
}

#[derive(Serialize, Deserialize)]
pub struct Reply(pub u16, pub Value, pub Option<String>);

impl Reply {
    fn error(status: u16, reason: &str) -> Self {
        Self(status, json!({"error":reason}), None)
    }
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
    body: &ChannelClearBody,
    channel: ChannelId,
    policy: u64,
    target: &str,
    lock: bool,
) -> Result<(Option<i64>, i64), Failure> {
    if body.login_check() {
        return Ok((None, 0));
    }
    let provider = body.provider.as_deref().ok_or("invalid_request")?;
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
    pool: &PgPool,
    bot: &str,
    target: &str,
    channel: ChannelId,
    body: ChannelClearBody,
    operation: Option<Uuid>,
    key: &str,
) -> Result<Reply, Failure> {
    use crate::services::session_host::surface_policy::{Relation, relation};
    let state = ForwardCallerContext::from_live_globals(Some(pool.clone()));
    let local = state.cluster_instance_id.as_deref().ok_or("owner")?;
    let nodes = super::node::choice::registry_nodes(Some(pool))
        .await
        .map_err(|_| "offline")?;
    let node = online(&nodes, target)?;
    let caps = &node["capabilities"];
    let wait = body
        .idle_family
        .as_ref()
        .map_or(75, |ids| 15 + 6 * ids.len() as u64);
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
            .map_err(|_| "invalid_request")?;
        if let Some(op) = operation {
            request = request.header("x-agentdesk-node-operation", op.to_string());
        }
        if let Some(event) = discord_event(&body, key) {
            request = request.header(CLEAR_EVENT, event.to_string());
        }
        let failure = |error: reqwest::Error| {
            let (cause, reason) = if error.is_timeout() {
                ("timeout", "unknown_result")
            } else if error.is_connect() {
                ("connect", "offline")
            } else if error.is_decode() {
                ("decode", "invalid_reply")
            } else {
                ("transport", "unknown_result")
            };
            tracing::warn!(cause, "channel control request failed");
            reason
        };
        let request = request.timeout(Duration::from_secs(wait)).json(&body);
        let response = request.send().await.map_err(failure)?;
        let status = response.status().as_u16();
        let mut values = response.headers().get_all(NODE_DELIVERIES).iter();
        let deliveries = match (values.next(), values.next()) {
            (None, _) => None,
            (Some(value), None) => Some(value.to_str().unwrap_or_default().to_owned()),
            _ => Some(String::new()),
        };
        let value = response.json().await.map_err(failure)?;
        return Ok(Reply(status, value, deliveries));
    }
    let has =
        |list: &Value, item: &str| list.as_array().is_some_and(|a| a.iter().any(|v| v == item));
    if !direct_relay(node) || !has(&caps["intake_worker"]["features"], CHANNEL_CONTROL) {
        return Err("upgrade");
    }
    let provider = body.provider.as_deref().ok_or("invalid_request")?;
    if !has(&caps["routing_owner"]["rest"], provider) {
        return Err("not_ready");
    }
    let policy = match relation(channel.get()) {
        Relation::Child { parent } => parent,
        Relation::NotChild => channel.get(),
        Relation::Unresolved => return Err("unresolved"),
    };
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
        generation: generation(pool, &body, channel, policy, target, false).await?,
        bot: bot.into(),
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
        if self.body.provider.as_deref() != Some(provider)
            || self.operation.is_some() != self.body.idle_family.is_some()
            || self.body.idle_family.is_some() == self.body.discord_actor.is_some()
        {
            return Err("invalid_request");
        }
        if generation(
            pool,
            &self.body,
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

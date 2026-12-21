use poise::serenity_prelude::ChannelId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::*;
use crate::services::channel_roles::config_projection::binding_provider;

pub const SOURCE: &str = "secretary_thread_worker";

pub fn parent_provider(config: &Config, parent: ChannelId, agent_id: &str) -> Option<ProviderKind> {
    if !config
        .discord
        .secretary_channels
        .iter()
        .any(|id| id.trim().parse::<u64>().ok() == Some(parent.get()))
    {
        return None;
    }
    let (agent, key, binding) = find_channel_binding(config, parent, None)?;
    if agent.id != agent_id
        || matches!(binding, AgentChannel::Detailed(channel) if !channel.thread_inherit)
    {
        return None;
    }
    binding_provider(agent, key, binding)
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct ThreadWorker {
    fingerprint: String,
    channel: Option<u64>,
    started: Option<WorkerStarted>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct WorkerStarted {
    pub channel: u64,
    pub turn_id: String,
    pub status: String,
}

pub enum Claim {
    Fresh(Admission),
    Replay(Option<WorkerStarted>),
}

pub struct Admission {
    pub metadata: Value,
    pub delegation: Delegation,
    reference: String,
}

pub async fn claim(
    pool: &PgPool,
    agent: &str,
    (parent, provider): (ChannelId, &ProviderKind),
    origin_id: &str,
    prompt: &str,
) -> Result<Claim, (u16, &'static str)> {
    let origin_id = origin_id.trim();
    if origin_id.is_empty() {
        return Err((400, "thread_worker_origin_required"));
    }
    if origin_id.contains('\0') || !valid_worker(agent) {
        return Err((400, "thread_worker_identity_invalid"));
    }
    let (metadata, reference) = caller_metadata(None, origin_id).map_err(|error| (400, error))?;
    let unavailable = (503, "delegation_route_unavailable");
    let fingerprint = hex::encode(Sha256::digest(prompt.as_bytes()));
    let candidate = CallerRoute {
        origin_id: origin_id.to_owned(),
        requester_agent: agent.to_owned(),
        requester_channel: parent.get(),
        requester_provider: provider.as_str().to_owned(),
        worker_agent: agent.to_owned(),
        thread_worker: Some(ThreadWorker {
            fingerprint: fingerprint.clone(),
            channel: None,
            started: None,
        }),
    };
    let inserted: Option<String> = sqlx::query_scalar(
        "INSERT INTO kv_meta (key, value) VALUES ($1, $2::JSONB::TEXT)
           ON CONFLICT (key) DO NOTHING RETURNING key",
    )
    .bind(&reference)
    .bind(sqlx::types::Json(&candidate))
    .fetch_optional(pool)
    .await
    .map_err(|_| unavailable)?;
    if inserted.is_some() {
        return Ok(Claim::Fresh(Admission {
            metadata,
            delegation: Delegation {
                origin: candidate.origin(),
                requester_provider: provider.clone(),
            },
            reference,
        }));
    }
    let existing = caller_route(pool, &reference)
        .await
        .map_err(|_| unavailable)?
        .ok_or(unavailable)?;
    let matching = existing.origin_id == origin_id
        && existing.requester_agent == agent
        && existing.worker_agent == agent
        && existing.requester_channel == parent.get()
        && existing.requester_provider == provider.as_str();
    match existing.thread_worker {
        Some(worker) if matching && worker.fingerprint == fingerprint => {
            Ok(Claim::Replay(worker.started))
        }
        _ => Err((400, "origin_id_conflict")),
    }
}

impl Admission {
    pub async fn bind_child(
        &self,
        pool: &PgPool,
        channel: ChannelId,
        parent_turn_id: Option<&str>,
    ) -> Result<(), String> {
        let parent = self.delegation.origin.requester_channel;
        if channel.get() == 0 || channel.get() == parent {
            return Err("thread_worker_target_unverified".into());
        }
        let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
        let updated = sqlx::query(
            "UPDATE kv_meta SET value = jsonb_set(value::JSONB, '{thread_worker,channel}', $2)::TEXT
               WHERE key = $1 AND value::JSONB #> '{thread_worker,channel}' = 'null'::JSONB",
        )
        .bind(&self.reference)
        .bind(json!(channel.get()))
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
        if updated.rows_affected() != 1 {
            return Err("thread_worker_target_already_bound".into());
        }
        record_target(
            pool,
            Some(&self.metadata),
            channel.get(),
            parent_turn_id,
            Some(&mut tx),
        )
        .await?;
        tx.commit().await.map_err(|error| error.to_string())
    }

    pub async fn store_started(
        &self,
        pool: &PgPool,
        started: &WorkerStarted,
    ) -> Result<(), String> {
        let value = serde_json::to_value(started).map_err(|error| error.to_string())?;
        let updated = sqlx::query(
            "UPDATE kv_meta SET value = jsonb_set(value::JSONB, '{thread_worker,started}', $2)::TEXT
               WHERE key = $1 AND value::JSONB #>> '{thread_worker,channel}' = $3
                 AND value::JSONB #> '{thread_worker,started}' = 'null'::JSONB",
        )
        .bind(&self.reference)
        .bind(value)
        .bind(started.channel.to_string())
        .execute(pool)
        .await
        .map_err(|error| error.to_string())?;
        if updated.rows_affected() != 1 {
            return Err("thread_worker_start_not_recorded".into());
        }
        Ok(())
    }
}

pub struct Scope {
    pub worker_agent: String,
    pub provider: String,
    pub parent: u64,
    pub child: Option<u64>,
    pub reference: String,
}

pub async fn scope(pool: &PgPool, origin_id: &str) -> Result<Option<Scope>, sqlx::Error> {
    let reference = receipt_reference(origin_id);
    let route = caller_route(pool, &reference).await?;
    Ok(route.and_then(|route| {
        let worker = route.thread_worker?;
        (route.origin_id == origin_id).then_some(Scope {
            worker_agent: route.worker_agent,
            provider: route.requester_provider,
            parent: route.requester_channel,
            child: worker.channel,
            reference,
        })
    }))
}

impl Scope {
    pub fn verifies(
        &self,
        (parent, child): (u64, u64),
        provider: &ProviderKind,
        role_id: Option<&str>,
        metadata: &Value,
    ) -> bool {
        self.parent == parent
            && self.child == Some(child)
            && self.provider == provider.as_str()
            && Some(self.worker_agent.as_str()) == role_id
            && metadata_receipt_origins(Some(metadata)).any(|origin| origin == self.reference)
    }
}

pub(super) fn child_of(route: &CallerRoute) -> Option<u64> {
    route.thread_worker.as_ref()?.channel
}

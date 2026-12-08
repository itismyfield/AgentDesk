//! The context a transition cleanup runs under: the channel's Bound Claude row
//! on this node, checked against its launch, this server's runtime and the channel's home.

use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::HealthRegistry;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind, resolve_session_row_pg,
};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedExecution, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    load_hosted_execution_pg,
};
use crate::domain::session_identity::SessionIdentity;
use crate::services::discord::SharedData;
use crate::services::provider::ProviderKind;
use crate::services::session_host::herdr_endpoints;
use crate::services::tui_o::writer::transition_port::Context;
use crate::services::tui_prompt_dedupe::binding_context::{
    SpawnNonceMarker, execution_context, observe_spawn_nonce_marker,
};

/// A tmux-hosted row whose live pane does not name its execution by a spawn marker.
pub(crate) const TMUX_NONCE_UNPROVEN: &str = "tmux_nonce_unproven";

/// The execution whose sources are considered for cleanup.
pub(crate) struct Target {
    pub channel: u64,
    pub session_key: String,
    pub nonce: String,
    /// The node its host runs the execution on, recorded as its sources' end.
    pub node: String,
}

/// How this node proves a Claude row's execution. Herdr records it in the row and an endpoint
/// registered here holds it; a tmux row records none, so its live local pane's spawn marker names it.
enum Hosting {
    Herdr(Box<HostedExecution>),
    Tmux(SessionIdentity),
}

impl Hosting {
    async fn load(pool: &PgPool, session_key: &str) -> Result<Self, String> {
        match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(session_key)).await {
            HostedLookup::Found(row) => match row.record {
                HostedRecord::Known(record) => Ok(Self::Herdr(Box::new(record))),
                HostedRecord::Legacy => SessionIdentity::parse(session_key)
                    .map(Self::Tmux)
                    .ok_or_else(|| "the row's key names no tmux session".into()),
                HostedRecord::Unknown(_) => Err("the row records no known execution".into()),
            },
            other => Err(format!("the row could not be read: {other:?}")),
        }
    }
}

/// The spawn marker of a live Claude pane this node hosts under the key's name, proven only when
/// its launch context names that pane for `channel` under this server's runtime root.
async fn tmux_nonce(identity: &SessionIdentity, channel: u64) -> Result<String, &'static str> {
    if identity.provider_from_key.as_deref() != Some(ProviderKind::Claude.as_str())
        || identity.host != crate::services::platform::session_host_label()
    {
        return Err("tmux_row_not_here");
    }
    let tmux = identity.tmux_name.clone();
    tokio::task::spawn_blocking(move || {
        // The host boundary admits only a session whose host evidence is local tmux.
        let liveness = crate::services::discord::host_liveness::observe_liveness(&tmux, None);
        if liveness != crate::services::provider::session_probe::SessionLiveness::Alive {
            return Err(TMUX_NONCE_UNPROVEN);
        }
        match observe_spawn_nonce_marker(&tmux) {
            SpawnNonceMarker::Known(nonce) if launch_names(&tmux, &nonce, channel).is_ok() => {
                Ok(nonce)
            }
            _ => Err(TMUX_NONCE_UNPROVEN),
        }
    })
    .await
    .map_err(|_| TMUX_NONCE_UNPROVEN)?
}

/// The channel's Claude execution as this node's host proves it.
pub(crate) async fn target(shared: &SharedData, channel: u64) -> Result<Target, &'static str> {
    let pool = shared.pg_pool.as_ref().ok_or("target_unavailable")?;
    let id = channel.to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: &shared.token_hash,
        channel_id: &id,
    };
    let (_, session_key) = resolve_session_row_pg(pool, None, Some("claude"), Some(identity))
        .await
        .ok()
        .flatten()
        .ok_or("target_unavailable")?;
    let hosting = Hosting::load(pool, &session_key).await;
    let (nonce, node) = match hosting.map_err(|_| "target_unavailable")? {
        Hosting::Herdr(record) => {
            let node = crate::config::session_hosts::local_node().ok_or("local_node_unknown")?;
            (record.execution_nonce, node)
        }
        Hosting::Tmux(identity) => (
            tmux_nonce(&identity, channel).await?,
            crate::services::platform::session_host_label(),
        ),
    };
    Ok(Target {
        channel,
        session_key,
        nonce,
        node,
    })
}

/// The context of `target`'s execution; a part that disagrees refuses it before a permit is taken.
/// The runtime lookup answers its one runtime for any channel, so the row is checked, not trusted.
pub(crate) async fn resolve_context(
    registry: &HealthRegistry,
    pool: &PgPool,
    target: &Target,
) -> Result<Context, String> {
    let (tmux, token) = match Hosting::load(pool, &target.session_key).await? {
        Hosting::Herdr(record) => {
            owned_here(&record, target)?;
            (record.owner.logical_key, record.owner.discord_token_hash)
        }
        Hosting::Tmux(identity) => {
            tmux_nonce(&identity, target.channel).await?;
            let token = identity.token_hash.unwrap_or_default();
            (identity.tmux_name, token)
        }
    };
    let channel = ChannelId::new(target.channel);
    let shared = registry.shared_for_provider_on_channel(&ProviderKind::Claude, channel);
    let shared = shared.await.ok_or("no Claude runtime is registered here")?;
    if shared.token_hash != token {
        return Err("the row's bot is not this runtime's".into());
    }
    launched(&tmux, target)?;
    Ok(Context {
        lock: shared.session_transition_locks.lock(channel),
        tmux,
        nonce: target.nonce.clone(),
        codex: None,
    })
}

/// Codex supplies observation only; the caller never promotes it into automatic Apply.
pub(crate) async fn resolve_codex_context(
    registry: &HealthRegistry,
    shared: std::sync::Arc<crate::services::discord::SharedData>,
    channel: u64,
) -> Result<Context, codex_context::Unavailable> {
    let prepared = codex_context::prepare(registry, shared.clone(), channel).await?;
    Ok(Context {
        lock: shared
            .session_transition_locks
            .lock(ChannelId::new(channel)),
        tmux: prepared.tmux,
        nonce: prepared.nonce,
        codex: Some(prepared.observer),
    })
}

/// The row is the target's Bound Claude execution, owned by this node and runtime root and placed
/// on an endpoint registered here.
fn owned_here(record: &HostedExecution, target: &Target) -> Result<(), String> {
    let owner = &record.owner;
    let root = crate::config::runtime_root().map(|root| root.display().to_string());
    let node = crate::config::session_hosts::local_node();
    let location = record.location.as_ref();
    let refused = if record.state != HostedState::Bound {
        "the execution is not Bound"
    } else if record.execution_nonce != target.nonce {
        "the row records another execution"
    } else if owner.channel_id != target.channel.to_string() {
        "the row is another channel's"
    } else if owner.provider != ProviderKind::Claude.as_str() {
        "the row is not Claude's"
    } else if node.as_deref() != Some(&owner.owner_node) {
        "another node owns the row"
    } else if location.is_none_or(|l| l.execution_node != owner.owner_node) {
        "the execution runs on another node"
    } else if root.as_deref() != Some(&owner.runtime_root) {
        "another runtime root owns the row"
    } else if herdr_endpoints().view(record).is_none() {
        "no endpoint registered here holds the execution"
    } else {
        return Ok(());
    };
    Err(refused.into())
}

/// The launch context and the pane's spawn marker still name the target's execution, launched
/// for its channel under this server's runtime root.
fn launched(tmux: &str, target: &Target) -> Result<(), String> {
    launch_names(tmux, &target.nonce, target.channel)?;
    match observe_spawn_nonce_marker(tmux) {
        SpawnNonceMarker::Known(nonce) if nonce == target.nonce => Ok(()),
        _ => Err("the pane's spawn marker names another execution".into()),
    }
}

/// The launch context of `nonce` names `tmux` for `channel` under this server's runtime root.
fn launch_names(tmux: &str, nonce: &str, channel: u64) -> Result<(), String> {
    let context = execution_context(ProviderKind::Claude.as_str(), nonce)?;
    let root = crate::config::runtime_root().map(|root| root.display().to_string());
    if context.tmux_session != tmux
        || context.channel_id != Some(channel)
        || root.as_deref() != Some(&context.owner_runtime_root)
    {
        return Err("the launch context names another execution".into());
    }
    Ok(())
}

pub(crate) mod automatic;
mod automatic_idle;
mod codex_census;
mod codex_context;

use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

use poise::serenity_prelude as discord;
use sqlx::PgPool;
use tokio::sync::Notify;
use uuid::Uuid;

use super::{discussion as replies, followup, publication};
use crate::db::decisions::discussion;
use crate::db::decisions::requests::{self, Lifecycle, PublicationState, RequestRow};
use crate::db::postgres::PooledAdvisoryLock;
use crate::services::discord::queue_io::waiting_inputs::load_waiting_queue;
use crate::services::discord::{
    Error, SharedData, decision_drain,
    health::{HealthRegistry, ThreadTurnRuntime, decision_target},
};
use crate::services::provider::ProviderKind;

pub(super) const LOCK: &str = "decision_publication";
const SWEEP: Duration = Duration::from_secs(15);
const FIRST_POST: Duration = Duration::from_secs(10);

static WAKE: Notify = Notify::const_new();

pub(super) fn wake() {
    WAKE.notify_waiters();
}

pub(in crate::services::discord) fn spawn(
    shared: &Arc<SharedData>,
    registry: &Arc<HealthRegistry>,
) {
    let Some(pool) = shared.pg_pool.clone() else {
        return;
    };
    let (shared, registry) = (Arc::downgrade(shared), Arc::downgrade(registry));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = tick.tick() => {},
                _ = WAKE.notified() => {},
            }
            let (Some(shared), Some(registry)) = (shared.upgrade(), registry.upgrade()) else {
                break;
            };
            if let Err(error) = sweep(&pool, &registry, &shared).await {
                tracing::warn!(%error, "decision forum work deferred");
            }
        }
    });
}

pub(in crate::services::discord) async fn sweep(
    pool: &PgPool,
    registry: &HealthRegistry,
    shared: &SharedData,
) -> Result<(), Error> {
    let Some((bot, app)) = identity(shared) else {
        return Ok(());
    };
    for id in discussion::live_requests(pool, bot, app).await? {
        if let Err(error) = process(pool, registry, shared, id).await {
            tracing::warn!(%id, %error, "decision forum item deferred");
        }
    }
    Ok(())
}

fn identity(shared: &SharedData) -> Option<(u64, u64)> {
    let ready = shared.bot_connected.load(Ordering::Acquire)
        && shared.restart.reconcile_done.load(Ordering::Acquire)
        && !shared.restart.restart_pending.load(Ordering::Acquire);
    let ctx = (shared.http.cached_serenity_ctx.get()).filter(|_| ready)?;
    let app = ctx.http.application_id()?;
    Some((ctx.cache.current_user().id.get(), app.get()))
}

pub(crate) async fn publish_now(
    pool: &PgPool,
    registry: &Arc<HealthRegistry>,
    id: Uuid,
) -> Result<(), Error> {
    let (pool, registry) = (pool.clone(), registry.clone());
    let publishing = tokio::spawn(async move {
        let request = requests::load(&pool, id)
            .await?
            .ok_or("decision request unavailable")?;
        let (logical, provider) = binding(&pool, &request).await?;
        let shared = runtime(&registry, logical, &provider).await?;
        process(&pool, &registry, &shared, id).await
    });
    tokio::time::timeout(FIRST_POST, publishing).await??
}

pub(super) async fn runtime(
    registry: &HealthRegistry,
    logical: discord::ChannelId,
    provider: &ProviderKind,
) -> Result<Arc<SharedData>, Error> {
    let shared = registry
        .shared_for_provider_on_channel(provider, logical)
        .await;
    shared.ok_or_else(|| "decision bot unavailable".into())
}

async fn process(
    pool: &PgPool,
    registry: &HealthRegistry,
    shared: &SharedData,
    id: Uuid,
) -> Result<(), Error> {
    let lock = PooledAdvisoryLock::acquire(pool, LOCK, &id.to_string()).await?;
    let result = process_locked(pool, registry, shared, id).await;
    lock.unlock().await?;
    result
}

async fn process_locked(
    pool: &PgPool,
    registry: &HealthRegistry,
    shared: &SharedData,
    id: Uuid,
) -> Result<(), Error> {
    use PublicationState::{Disabled, Pending, Posting};
    let (Some((bot, app)), Some(owner)) = (identity(shared), publication::owner(shared).await)
    else {
        return Ok(());
    };
    let ctx = shared
        .http
        .cached_serenity_ctx
        .get()
        .ok_or("decision bot unavailable")?;
    let load = || async {
        let request = requests::load(pool, id).await?;
        request.ok_or_else(|| Error::from("decision request unavailable"))
    };
    let mut request = load().await?;
    if request.publication.publication == Pending && request.closed_at.is_none() {
        let (logical, provider) = binding(pool, &request).await?;
        let bound = runtime(registry, logical, &provider).await?;
        if !std::ptr::eq(bound.as_ref(), shared) {
            return Ok(());
        }
        publication::publish(pool, registry, ctx, &request, owner).await?;
        request = load().await?;
    }
    let own = (Some(bot.to_string()), Some(app.to_string()));
    if own
        != (
            request.provider_bot_id.clone(),
            request.provider_application_id.clone(),
        )
    {
        return Ok(());
    }
    if request.publication.publication == Posting && request.scan_due {
        publication::reconcile(pool, &ctx.http, &request).await?;
        request = load().await?;
    }
    if request.publication.publication != Disabled {
        return Ok(());
    }
    if request.scan_due
        && let Err(error) = replies::catch_up(pool, &ctx.http, &request, owner).await
    {
        tracing::warn!(%id, %error, "decision replies left for the next scan");
    }
    if let Err(error) = deliver(pool, registry, &request).await {
        tracing::warn!(%id, %error, "decision input left for the next sweep");
    }
    followup::notify_settled(pool, id).await?;
    let request = load().await?;
    let projected = publication::project(pool, registry, &ctx.http, &request, owner).await;
    if request.lifecycle == Lifecycle::Closed && projected.is_err() {
        tracing::warn!(%id, "decision thread left open for its next moderation");
    }
    projected
}

async fn deliver(
    pool: &PgPool,
    registry: &HealthRegistry,
    request: &RequestRow,
) -> Result<(), Error> {
    let target: discord::ChannelId = request.target_channel_id.parse()?;
    let pending = discussion::pending(pool, request.request_id).await?;
    let open = crate::db::decisions::unsettled(pool, Some(target.get()), None).await?;
    if pending.is_empty() && open.is_empty() {
        return Ok(());
    }
    let (logical, provider) = binding(pool, request).await?;
    if !open.is_empty() {
        let shared = runtime(registry, logical, &provider).await?;
        let mailbox = load_waiting_queue(&shared, &provider, target).await?;
        decision_drain::note_open();
        decision_drain::settle_channel(pool, &mailbox, target.get()).await;
        decision_drain::queued::end_removed(pool, &mailbox, &open).await;
    }
    let thread = match logical == target || pending.is_empty() {
        true => None,
        false => {
            let read = ThreadTurnRuntime::read(registry, logical, &provider, target);
            let (parent, thread) = read.await?;
            if parent != Some(logical.get()) || !thread.parent_consistent() {
                return Err("decision target parent changed".into());
            }
            Some(thread)
        }
    };
    for (id, text) in pending {
        let input = (id, text.as_str());
        decision_target::deliver_once(registry, pool, input, &provider, thread.as_ref()).await?;
    }
    Ok(())
}

pub(super) async fn binding(
    pool: &PgPool,
    request: &RequestRow,
) -> Result<(discord::ChannelId, ProviderKind), Error> {
    let logical: discord::ChannelId = request.logical_channel_id.parse()?;
    let bindings =
        crate::db::agents::load_agent_channel_bindings_pg(pool, &request.agent_id).await?;
    let is_logical = |bound: &str| {
        let channel = crate::config::resolve_channel_alias(bound).or_else(|| bound.parse().ok());
        channel == Some(logical.get())
    };
    let provider = bindings.and_then(|bindings| bindings.provider_for_channel(is_logical));
    Ok((
        logical,
        provider.ok_or("decision target binding unavailable")?,
    ))
}

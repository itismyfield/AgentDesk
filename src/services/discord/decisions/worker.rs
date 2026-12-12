use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use poise::serenity_prelude as discord;
use sqlx::PgPool;
use tokio::sync::Notify;

use crate::db::decisions::{
    discussion,
    requests::{self, PublicationState, RequestRow},
};
use crate::db::postgres::PooledAdvisoryLock;
use crate::services::discord::{
    Error, SharedData,
    health::{HealthRegistry, ThreadTurnRuntime, decision_target},
};
use crate::services::provider::ProviderKind;

use super::{discussion as ingress, publication};

static WAKE: Notify = Notify::const_new();

pub(super) fn wake() {
    WAKE.notify_waiters();
}

pub(in crate::services::discord) fn spawn(
    ctx: &discord::Context,
    shared: &Arc<SharedData>,
    registry: &Arc<HealthRegistry>,
) {
    let Some(pool) = shared.pg_pool.clone() else {
        return;
    };
    let (ctx, shared, registry) = (
        ctx.clone(),
        Arc::downgrade(shared),
        Arc::downgrade(registry),
    );
    let mut tick = tokio::time::interval(Duration::from_secs(15));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tick.tick() => {},
                _ = WAKE.notified() => {},
            }
            let (Some(shared), Some(registry)) = (shared.upgrade(), registry.upgrade()) else {
                break;
            };
            if !shared.bot_connected.load(Ordering::Acquire) {
                break;
            }
            if let Err(error) = sweep(&pool, &registry, &ctx, &shared).await {
                tracing::warn!(%error, "decision forum work deferred");
            }
        }
    });
}

pub(in crate::services::discord) async fn sweep(
    pool: &PgPool,
    registry: &HealthRegistry,
    ctx: &discord::Context,
    shared: &SharedData,
) -> Result<(), Error> {
    let (Some(owner), Some(app)) = (publication::owner(shared).await, ctx.http.application_id())
    else {
        return Ok(());
    };
    let bot = ctx.cache.current_user().id.get();
    for id in discussion::live_items(pool, bot, app.get()).await? {
        if let Err(error) = process(pool, registry, ctx, shared, owner, id).await {
            tracing::warn!(%id, %error, "decision forum item deferred");
        }
    }
    Ok(())
}

async fn process(
    pool: &PgPool,
    registry: &HealthRegistry,
    ctx: &discord::Context,
    shared: &SharedData,
    owner: discord::UserId,
    id: uuid::Uuid,
) -> Result<(), Error> {
    let Some(request) = requests::load(pool, id, None).await? else {
        return Ok(());
    };
    if request.publication.publication == PublicationState::Pending {
        let (logical, provider) = binding(pool, &request).await?;
        if provider == shared.provider
            && registry
                .shared_for_provider_on_channel(&provider, logical)
                .await
                .is_some_and(|runtime| std::ptr::eq(runtime.as_ref(), shared))
        {
            publication::publish(pool, registry, id, logical.get(), &provider).await?;
        }
        return Ok(());
    }
    let lock = PooledAdvisoryLock::acquire(pool, "decision_publication", &id.to_string()).await?;
    let result = async {
        let Some(item) = discussion::publication(pool, id).await? else {
            return Ok(());
        };
        if item.provider_bot_id.parse::<discord::UserId>()? != ctx.cache.current_user().id
            || Some(
                item.provider_application_id
                    .parse::<discord::ApplicationId>()?,
            ) != ctx.http.application_id()
        {
            return Ok(());
        }
        if item.state == PublicationState::Posting {
            return publication::reconcile(pool, ctx, &item).await;
        }
        if item.state == PublicationState::Open
            && let Err(error) = ingress::catch_up(pool, &ctx.http, &item, &request, owner).await
        {
            tracing::warn!(%id, %error, "decision replies left for the next scan");
        }
        let projection = publication::project(
            pool,
            registry,
            ctx,
            &item,
            &request,
            (owner, &shared.provider),
        )
        .await;
        deliver_pending(pool, registry, shared, &request).await?;
        projection
    }
    .await;
    lock.unlock().await?;
    result
}

async fn deliver_pending(
    pool: &PgPool,
    registry: &HealthRegistry,
    shared: &SharedData,
    request: &RequestRow,
) -> Result<(), Error> {
    if !shared.restart.reconcile_done.load(Ordering::Acquire)
        || shared.restart.restart_pending.load(Ordering::Acquire)
    {
        return Ok(());
    }
    let pending = discussion::pending(pool, request.request_id).await?;
    let target: discord::ChannelId = request.target_channel_id.parse()?;
    super::super::decision_drain::queued::settle_started(Some(pool), target.get()).await;
    if pending.is_empty() {
        return Ok(());
    }
    let (logical, provider) = binding(pool, request).await?;
    let thread = if logical == target {
        None
    } else {
        let (parent, thread) =
            ThreadTurnRuntime::read(registry, logical, &provider, target).await?;
        if parent != Some(logical.get()) || !thread.parent_consistent() {
            return Err("decision target parent changed".into());
        }
        Some(thread)
    };
    for (id, text) in pending {
        decision_target::deliver_once_on(registry, pool, (id, &text), &provider, thread.as_ref())
            .await?;
    }
    Ok(())
}

async fn binding(
    pool: &PgPool,
    request: &RequestRow,
) -> Result<(discord::ChannelId, ProviderKind), Error> {
    let logical: discord::ChannelId = request.logical_channel_id.parse()?;
    let bindings =
        crate::db::agents::load_agent_channel_bindings_pg(pool, &request.agent_id).await?;
    let provider = bindings
        .and_then(|bindings| {
            bindings.provider_for_channel(|bound| {
                crate::config::resolve_channel_alias(bound).or_else(|| bound.parse().ok())
                    == Some(logical.get())
            })
        })
        .ok_or("decision target binding unavailable")?;
    Ok((logical, provider))
}

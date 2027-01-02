use crate::services::chat::outbound::bot_http;
use crate::services::chat::status::HealthRegistry;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;

use crate::domain::ids::ChannelId;
use sqlx::PgPool;
use uuid::Uuid;

use super::publication::Audience;
use super::runtime::{LOCK, WAKE, binding};
use super::{discussion as replies, followup, publication};
use crate::db::decisions::discussion;
use crate::db::decisions::requests::{self, PublicationState, RequestRow};
use crate::db::postgres::PooledAdvisoryLock;
use crate::services::chat::outbound::bot_http::BotHandles;
use crate::services::chat::pg_wakeup::{self, Topic};
use crate::services::chat::queue::waiting_inputs::load_waiting_queue;
use crate::services::chat::{Error, SharedData, decision_drain, user_pairing};

const SWEEP: Duration = Duration::from_secs(15);
const FIRST_POST: Duration = Duration::from_secs(10);

pub fn spawn(shared: &Arc<SharedData>, registry: Arc<HealthRegistry>, bots: Arc<BotHandles>) {
    let Some(pool) = shared.pg_pool.clone() else {
        return;
    };
    let mut grants = shared.restart.grant_fence().changes();
    let (shared, registry, bots) = (
        Arc::downgrade(shared),
        Arc::downgrade(&registry),
        Arc::downgrade(&bots),
    );
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut wake = Box::pin(WAKE.notified());
        let mut pairings = pg_wakeup::subscribe(&pool, Topic::UserPairing);
        loop {
            tokio::select! {
                _ = tick.tick() => {},
                _ = &mut wake => {},
                _ = grants.changed() => {},
                () = pairings.changed() => {},
            }
            wake.set(WAKE.notified());
            let (Some(shared), Some(registry), Some(bots)) =
                (shared.upgrade(), registry.upgrade(), bots.upgrade())
            else {
                break;
            };
            if let Err(error) = sweep(&pool, registry.as_ref(), &bots, &shared).await {
                tracing::warn!(%error, "decision forum work deferred");
            }
        }
    });
}

pub async fn sweep(
    pool: &PgPool,
    registry: &HealthRegistry,
    bots: &BotHandles,
    shared: &SharedData,
) -> Result<(), Error> {
    let Some((bot, app)) = identity(shared) else {
        return Ok(());
    };
    if let Err(error) = user_pairing::sweep(pool, registry, shared, bot).await {
        tracing::warn!(%error, "device pairing requests left for the next check");
    }
    if shared.restart.reconcile_done.load(Ordering::Acquire)
        && crate::config::remote_agents::has_work()
        && let Err(error) = super::work_result::settle(pool).await
    {
        tracing::warn!(%error,"external decision settlement deferred");
    }
    for id in discussion::live_requests(pool, bot, app).await? {
        if let Err(error) = process(pool, registry, bots, shared, id).await {
            tracing::warn!(%id, %error, "decision forum item deferred");
        }
    }
    Ok(())
}

fn identity(shared: &SharedData) -> Option<(u64, u64)> {
    let ready = shared.bot_connected.load(Ordering::Acquire)
        && !shared.restart.shutting_down.load(Ordering::Acquire)
        && !shared.restart.restart_pending.load(Ordering::Acquire);
    let ctx = (bot_http::context(&shared.http)).filter(|_| ready)?;
    let app = ctx.http.application_id()?;
    Some((ctx.cache.current_user().id.get(), app.get()))
}

pub async fn publish_now(
    pool: &PgPool,
    registry: Arc<HealthRegistry>,
    bots: Arc<BotHandles>,
    id: Uuid,
) -> Result<(), Error> {
    let pool = pool.clone();
    let publishing = tokio::spawn(async move {
        let request = requests::load(&pool, id)
            .await?
            .ok_or("decision request unavailable")?;
        let (logical, provider) = binding(&pool, &request).await?;
        let shared = registry.bound(logical, &provider).await?;
        process(&pool, registry.as_ref(), &bots, &shared, id).await
    });
    tokio::time::timeout(FIRST_POST, publishing).await??
}

async fn process(
    pool: &PgPool,
    registry: &HealthRegistry,
    bots: &BotHandles,
    shared: &SharedData,
    id: Uuid,
) -> Result<(), Error> {
    let lock = PooledAdvisoryLock::acquire(pool, LOCK, &id.to_string()).await?;
    let result = process_locked(pool, registry, bots, shared, id).await;
    lock.unlock().await?;
    result
}

async fn process_locked(
    pool: &PgPool,
    registry: &HealthRegistry,
    bots: &BotHandles,
    shared: &SharedData,
    id: Uuid,
) -> Result<(), Error> {
    use PublicationState::{Disabled, Pending, Posting};
    let Some((bot, app)) = identity(shared) else {
        return Ok(());
    };
    let ctx = bot_http::context(&shared.http).ok_or("decision bot unavailable")?;
    let load = || async {
        let request = requests::load(pool, id).await?;
        request.ok_or_else(|| Error::from("decision request unavailable"))
    };
    let request = load().await?;
    if !shared.delivery_ready(request.target_channel_id.parse()?) {
        return Ok(());
    }
    let Some(audience) = Audience::of(shared, &request).await else {
        return Ok(());
    };
    if request.closed_at.is_none()
        && request.selected_at.is_none()
        && request
            .expires_at
            .is_some_and(|at| at <= chrono::Utc::now())
    {
        let mut tx = pool.begin().await?;
        discussion::end_if_decided(&mut tx, id).await?;
        tx.commit().await?;
    }
    let sync = async |place: &str, refresh: bool| -> Result<(), Error> {
        let read = async || {
            requests::load_place(pool, id, place)
                .await?
                .ok_or_else(|| Error::from("decision request unavailable"))
        };
        let mut card = read().await?;
        if !refresh
            && card.scope == place
            && card.publication.publication == Pending
            && card.closed_at.is_none()
        {
            let (logical, provider) = binding(pool, &card).await?;
            let bound = registry.bound(logical, &provider).await?;
            if !std::ptr::eq(bound.as_ref(), shared) {
                return Ok(());
            }
            publication::publish(pool, bots, ctx, &card, audience).await?;
            card = read().await?;
        }
        if card.provider_bot_id != Some(bot.to_string())
            || card.provider_application_id != Some(app.to_string())
        {
            return Ok(());
        }
        if !refresh && card.publication.publication == Posting && card.scan_due {
            publication::reconcile(pool, &ctx.http, &card).await?;
            card = read().await?;
        }
        if card.publication.publication != Disabled || card.post_deleted {
            return Ok(());
        }
        let projected = publication::project(
            pool,
            bots,
            &ctx.http,
            &card,
            audience.notification_recipient(card.blocking),
        )
        .await;
        if refresh {
            return projected;
        }
        if card.work_digest.is_some() {
            adk_runtime::services::remote_agent_mailbox::work::announce(pool, &card).await?;
        } else {
            let blocking_due = card.blocking && discussion::blocking_due(pool, id, place).await?;
            if card.scan_due || blocking_due {
                replies::catch_up(pool, &ctx.http, &card, audience).await?;
                if place == "forum" && card.scan_due {
                    followup::remind_unanswered(pool, id).await?;
                }
            }
            if blocking_due {
                let (logical, provider) = binding(pool, &card).await?;
                let bound = registry.bound(logical, &provider).await?;
                let body = followup::blocking_payload(&card);
                let hash = super::project::settlement::digest(body.as_deref().unwrap_or_default());
                if let Some(claim) = discussion::claim_blocking(pool, id, place, &hash).await? {
                    let pool = pool.clone();
                    tokio::spawn(async move {
                        let send = || async {
                            let recipient = Audience::of(&bound, &card)
                                .await
                                .and_then(|by| by.recipient);
                            let config = crate::config::snapshot();
                            let config = config
                                .as_ref()
                                .and_then(|c| c.discord.decisions.blocking_imessage.as_ref());
                            followup::send_blocking_imessage(config, recipient, body.as_deref())
                                .await
                        };
                        if let Err(error) =
                            followup::dispatch_blocking(&pool, (id, claim), &card.place, send).await
                        {
                            tracing::warn!(%id, %error, "blocking decision alert status unavailable");
                        }
                    });
                }
            }
        }
        projected
    };
    let sync_places = async |refresh| match request.scope.as_str() {
        "forum" => sync("forum", refresh).await,
        "dm" => sync("dm", refresh).await,
        "both" => {
            let (forum, dm) = tokio::join!(sync("forum", refresh), sync("dm", refresh));
            forum.and(dm)
        }
        _ => Ok(()),
    };
    let projected = sync_places(false).await;
    let initial = &request;
    let request = load().await?;
    if (request.publication.publication == Disabled || request.post_deleted)
        && request.provider_bot_id == Some(bot.to_string())
        && request.provider_application_id == Some(app.to_string())
    {
        if !request.record_only
            && let Err(error) = deliver(pool, registry, shared, &request).await
        {
            tracing::warn!(%id,%error,"decision input left for the next sweep");
        }
        if !request.post_deleted && request.work_digest.is_none() {
            followup::notify_settled(pool, id).await?;
            if request.scope != "dm"
                && !shared.restart.input_grants.stopped()
                && request.selected_at.is_some()
                && request.closed_at.is_none()
                && crate::db::global_stop::current(pool).await?.is_none()
            {
                followup::remind_result(pool, id).await?;
            }
        }
        if !request.post_deleted {
            let latest = load().await?;
            if latest.lifecycle != initial.lifecycle
                || latest.delivery != initial.delivery
                || latest.conclusion != initial.conclusion
            {
                sync_places(true).await?;
            }
        }
    }
    projected
}

async fn deliver(
    pool: &PgPool,
    registry: &HealthRegistry,
    worker: &SharedData,
    request: &RequestRow,
) -> Result<(), Error> {
    let target: ChannelId = request.target_channel_id.parse()?;
    let pending = discussion::pending(pool, request.request_id).await?;
    let open = crate::db::decisions::unsettled(pool, Some(target.get()), None).await?;
    if pending.is_empty() && open.is_empty() {
        return Ok(());
    }
    let (logical, provider) = binding(pool, request).await?;
    if !open.is_empty() {
        let shared = registry.bound(logical, &provider).await?;
        let mailbox = load_waiting_queue(&shared, &provider, target).await?;
        decision_drain::note_open();
        decision_drain::settle_channel(pool, &mailbox, target.get()).await;
    }
    if worker.restart.input_grants.stopped() {
        return Ok(());
    }
    registry
        .deliver(pool, (logical, target), &provider, pending)
        .await
}

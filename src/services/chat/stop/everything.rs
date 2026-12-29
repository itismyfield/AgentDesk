use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::{ChannelId, SharedData, local_api, mailbox_probe, pg_wakeup, queue};
use crate::db::global_stop;
use crate::domain::provider::ProviderKind;

const RETRY: Duration = Duration::from_secs(5);

#[cfg(unix)]
async fn end_busy(shared: &Arc<SharedData>, channel: ChannelId) -> Result<(), String> {
    use super::session_termination::restart_recovery::{self as restart, Applied, Selected};
    let _gate = queue::input_owner::restart_gate::Gate::begin(shared, channel, false)?;
    let expected_busy = mailbox_probe::observed_channel_turn(shared, channel)
        .await
        .ok_or("global stop turn unreadable")?;
    let target = match restart::select(shared, &shared.provider, channel).await {
        Selected::Target(target) => target,
        Selected::External if !expected_busy => return Ok(()),
        Selected::Vacant | Selected::External => {
            return local_api::end_channel_turn(channel.get()).await.map(drop);
        }
        _ => return Err("global stop restart target unconfirmed".into()),
    };
    if !expected_busy && target.dispatch.is_none() {
        let owner = match shared.restart.native_channel_owners.get() {
            Some(owners) if !target.live() => owners.existing(channel.get()).await?,
            _ => None,
        };
        let Some(owner) = owner else {
            return Ok(());
        };
        let store = owner.lock().await;
        if !store.settlement().attempts().any(|(id, _)| {
            store
                .restart_group(id, &target.record.execution_nonce)
                .is_some()
        }) {
            return Ok(());
        }
    }
    let epoch = crate::services::hosted_launch::clear_epoch::snapshot(
        shared.provider.as_str(),
        &shared.token_hash,
        channel.get(),
    );
    let expected = restart::expected_for_restart(shared, &target.record, target.dispatch.clone())
        .await
        .map_err(|e| e.outcome().1)?;
    match restart::terminate_restart(shared, *target, expected, Arc::new(epoch), "global_stop")
        .await
        .map_err(|e| e.outcome().1)?
    {
        Applied::Ended | Applied::Cleared => Ok(()),
        _ => Err("global stop input return pending".into()),
    }
}

pub fn follow(shared: &Arc<SharedData>) -> impl Future<Output = ()> + Send + use<> {
    let pool = shared.pg_pool.clone();
    shared.restart.input_grants.set_stopped(pool.is_some());
    let runtime = Arc::downgrade(shared);
    async move {
        let Some(pool) = pool else {
            return;
        };
        let mut wake = pg_wakeup::subscribe(&pool, pg_wakeup::Topic::GlobalStop);
        let mut interrupted = None;
        loop {
            wake.begin_read();
            let Some(shared) = runtime.upgrade() else {
                return;
            };
            let settled = match apply(&shared, &pool, &mut interrupted).await {
                Ok(settled) => settled,
                Err(error) => {
                    tracing::warn!(%error, "global stop reconciliation deferred");
                    false
                }
            };
            drop(shared);
            let pause = if settled { pg_wakeup::FALLBACK } else { RETRY };
            let _ = tokio::time::timeout(pause, wake.changed()).await;
        }
    }
}

pub async fn apply(
    shared: &Arc<SharedData>,
    pool: &sqlx::PgPool,
    interrupted: &mut Option<DateTime<Utc>>,
) -> Result<bool, sqlx::Error> {
    let mark = global_stop::current(pool).await?;
    let changed = shared.restart.input_grants.set_stopped(mark.is_some());
    let Some(mark) = mark else {
        *interrupted = None;
        if changed {
            queue::backstop::reconcile_all_ready_idle_queues(
                shared,
                &shared.provider,
                "global_resume",
            )
            .await;
        }
        return Ok(true);
    };
    let returning =
        cfg!(unix) && matches!(shared.provider, ProviderKind::Claude | ProviderKind::Codex);
    if !returning && *interrupted == Some(mark.stopped_at) {
        return Ok(true);
    }
    let recovered = shared.restart.reconcile_done.load(Ordering::Acquire);
    if !recovered || !local_api::listening().await {
        return Ok(false);
    }
    let running = mailbox_probe::settled_turn_channels(shared).await;
    let hosted = running_session_channels(
        pool,
        shared.provider.as_str(),
        &shared.token_hash,
        crate::config::session_hosts::local_node().as_deref(),
        returning,
    )
    .await?;
    let mailboxes = shared.mailboxes.snapshot_all().await;
    let mut channels = running.with_mailboxes(&mailboxes).channels;
    channels.extend(hosted.iter().filter_map(|id| id.parse::<ChannelId>().ok()));
    let stops = channels.into_iter().map(|channel| async move {
        let channel_id = channel.get();
        let result = async {
            #[cfg(unix)]
            if returning {
                return end_busy(shared, channel).await;
            }
            local_api::end_channel_turn(channel_id).await.map(drop)
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(channel_id, %error, "global stop left a running turn");
        }
    });
    futures::future::join_all(stops).await;
    if !returning {
        *interrupted = Some(mark.stopped_at);
    }
    Ok(!returning)
}

pub(super) async fn running_session_channels(
    pool: &sqlx::PgPool,
    provider: &str,
    token_hash: &str,
    executor: Option<&str>,
    returning: bool,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT COALESCE(thread_channel_id, channel_id) FROM sessions
          WHERE provider = $1 AND identity_kind = 'discord_channel'
            AND discord_token_hash = $2 AND instance_id = $3
            AND (($4 AND (status = 'turn_active' OR active_dispatch_id IS NOT NULL
                           OR (hosted_execution->>'state' = 'retired'
                               AND hosted_execution->'ownership' IS NULL)))
                 OR (NOT $4 AND status IN ('disconnected', 'turn_active')
                            AND hosted_execution->>'state' = 'bound'))
            AND COALESCE(thread_channel_id, channel_id) IS NOT NULL",
    )
    .bind(provider)
    .bind(token_hash)
    .bind(executor)
    .bind(returning)
    .fetch_all(pool)
    .await
}

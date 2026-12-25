use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::{ChannelId, SharedData, internal_api, mailbox_probe, pg_wakeup, queue_io};
use crate::db::global_stop;

const RETRY: Duration = Duration::from_secs(5);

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

async fn apply(
    shared: &Arc<SharedData>,
    pool: &sqlx::PgPool,
    interrupted: &mut Option<DateTime<Utc>>,
) -> Result<bool, sqlx::Error> {
    let mark = global_stop::current(pool).await?;
    let changed = shared.restart.input_grants.set_stopped(mark.is_some());
    let Some(mark) = mark else {
        *interrupted = None;
        if changed {
            queue_io::backstop::reconcile_all_ready_idle_queues(
                shared,
                &shared.provider,
                "global_resume",
            )
            .await;
        }
        return Ok(true);
    };
    if *interrupted == Some(mark.stopped_at) {
        return Ok(true);
    }
    let recovered = shared.restart.reconcile_done.load(Ordering::Acquire);
    if !recovered || !internal_api::listening().await {
        return Ok(false);
    }
    let running = mailbox_probe::settled_turn_channels(shared).await;
    if !running.complete() {
        return Ok(false);
    }
    let hosted = sqlx::query_scalar::<_, String>(
        "SELECT COALESCE(thread_channel_id, channel_id) FROM sessions
          WHERE provider = $1 AND identity_kind = 'discord_channel'
            AND discord_token_hash = $2 AND instance_id = $3
            AND status IN ('disconnected', 'turn_active')
            AND hosted_execution->>'state' = 'bound'
            AND COALESCE(thread_channel_id, channel_id) IS NOT NULL",
    )
    .bind(shared.provider.as_str())
    .bind(&shared.token_hash)
    .bind(crate::config::session_hosts::local_node())
    .fetch_all(pool)
    .await?;
    let mailboxes = shared.mailboxes.snapshot_all().await;
    let mut channels = running.with_mailboxes(&mailboxes).channels;
    channels.extend(hosted.iter().filter_map(|id| id.parse::<ChannelId>().ok()));
    let stops = channels.into_iter().map(|channel| async move {
        let channel_id = channel.get();
        if let Err(error) = internal_api::end_channel_turn(channel_id).await {
            tracing::warn!(channel_id, %error, "global stop left a running turn");
        }
    });
    futures::future::join_all(stops).await;
    *interrupted = Some(mark.stopped_at);
    Ok(true)
}

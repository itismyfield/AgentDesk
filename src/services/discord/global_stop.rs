use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::{DateTime, Utc};

use super::{SharedData, internal_api, pg_wakeup, queue_io};
use crate::db::global_stop::{GlobalStop, current};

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
            let mark = current(&pool).await;
            let Some(shared) = runtime.upgrade() else {
                return;
            };
            let settled = match mark {
                Ok(mark) => apply(&shared, mark, &mut interrupted).await,
                Err(error) => {
                    tracing::warn!(%error, "global stop mark unreadable; queue grants keep their last state");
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
    mark: Option<GlobalStop>,
    interrupted: &mut Option<DateTime<Utc>>,
) -> bool {
    let changed = shared.restart.input_grants.set_stopped(mark.is_some());
    let Some(mark) = mark else {
        if changed {
            queue_io::backstop::reconcile_all_ready_idle_queues(
                shared,
                &shared.provider,
                "global_resume",
            )
            .await;
        }
        return true;
    };
    if *interrupted == Some(mark.stopped_at) {
        return true;
    }
    let recovered = shared.restart.reconcile_done.load(Ordering::Acquire);
    if !recovered || !internal_api::listening().await {
        return false;
    }
    *interrupted = Some(mark.stopped_at);
    interrupt_turns(shared).await;
    true
}

async fn interrupt_turns(shared: &SharedData) {
    let channels = shared.mailboxes.snapshot_all().await.into_iter();
    let running = channels.filter(|(_, turn)| turn.cancel_token.is_some());
    let stops = running.map(|(channel, _)| async move {
        if let Err(error) = internal_api::end_channel_turn(channel.get()).await {
            tracing::warn!(channel_id = channel.get(), %error, "global stop left a running turn");
        }
    });
    futures::future::join_all(stops).await;
}

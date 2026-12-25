//! Host and occupancy observations for stale thread and fixed-channel session GC.
use sqlx::PgPool;

use crate::db::dispatched_sessions::hosted_execution::CleanupRow;
use crate::db::dispatched_sessions::{
    child_retirement_is_current_pg, delete_stale_thread_cleanup_row_pg,
    load_stale_thread_cleanup_rows_pg,
};
use crate::db::session_agent_resolution::parse_thread_channel_id_from_session_key;
#[cfg(any(test, feature = "test-support"))]
use crate::services::session_host::SessionPresence;
use crate::services::tui_o::store::thread_children::ChildStore;

pub async fn gc_stale_thread_sessions_pg(pool: &PgPool, children: &impl ChildStore) -> Vec<String> {
    collect(pool, |_| async { true }, children).await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn gc_stale_thread_sessions_with_probe_pg<F, Fut>(pool: &PgPool, probe: F) -> Vec<String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = SessionPresence>,
{
    gc_stale_thread_sessions_retiring_pg(pool, probe, &()).await
}

#[cfg(any(test, feature = "test-support"))]
pub async fn gc_stale_thread_sessions_retiring_pg<F, Fut>(
    pool: &PgPool,
    probe: F,
    children: &impl ChildStore,
) -> Vec<String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = SessionPresence>,
{
    collect(
        pool,
        |key| {
            let result = probe(key);
            async move { result.await == SessionPresence::Missing }
        },
        children,
    )
    .await
}

async fn collect<F, Fut>(pool: &PgPool, witness: F, children: &impl ChildStore) -> Vec<String>
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let candidates = match load_stale_thread_cleanup_rows_pg(pool).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                "[dispatched-sessions] gc_stale_thread_sessions_pg: failed to delete stale sessions: {error}"
            );
            return Vec::new();
        }
    };
    let mut deleted = Vec::new();
    for (row, retained) in candidates {
        let Some(key) = row.session_key.as_deref() else {
            continue;
        };
        let pinned = parse_thread_channel_id_from_session_key(key)
            .and_then(|thread| Some((children.pin(thread.parse().ok()?)?, thread)));
        if (retained && pinned.is_none())
            || !row.record_deletable()
            || !witness(key.to_owned()).await
        {
            continue;
        }
        if !retained {
            if !delete_stale_thread_cleanup_row_pg(pool, &row)
                .await
                .unwrap_or(false)
            {
                continue;
            }
            deleted.push(key.to_owned());
        }
        if let Some((pinned, thread)) = pinned {
            retire_child_store(pool, children, &thread, pinned, retained.then_some(&row)).await;
        }
    }
    for (thread, pinned) in children.pin_unused() {
        retire_child_store(pool, children, &thread.to_string(), pinned, None).await;
    }
    deleted
}

async fn retire_child_store<C: ChildStore>(
    pool: &PgPool,
    children: &C,
    thread: &str,
    pinned: C::Pinned,
    retained: Option<&CleanupRow>,
) {
    let current = || child_retirement_is_current_pg(pool, thread, retained);
    if !current().await.unwrap_or(false) {
        return;
    }
    let successor = Box::pin(async {
        current()
            .await
            .map(|current| !current)
            .map_err(|error| format!("successor read failed: {error}"))
    });
    match children.retire(pinned, successor).await {
        Ok(()) => tracing::info!(
            thread_channel_id = thread,
            "[dispatched-sessions] thread child store retired"
        ),
        Err(reason) => tracing::warn!(
            thread_channel_id = thread,
            %reason,
            "[dispatched-sessions] thread child store retirement refused; the store stays active"
        ),
    }
}

#[cfg(test)]
mod tests_pg;

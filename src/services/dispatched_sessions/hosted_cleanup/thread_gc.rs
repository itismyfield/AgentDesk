//! Host and occupancy observations for stale thread and fixed-channel session GC.
use sqlx::PgPool;

use crate::db::dispatched_sessions::{
    delete_stale_thread_cleanup_row_pg, load_stale_thread_cleanup_rows_pg, thread_session_exists_pg,
};
use crate::db::session_agent_resolution::parse_thread_channel_id_from_session_key;
#[cfg(any(test, feature = "test-support"))]
use crate::services::session_host::SessionPresence;
use crate::services::session_selector_validity::idle_cleanup_session_is_unoccupied;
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
            Vec::new()
        }
    };
    let mut deleted = Vec::new();
    for row in candidates {
        let Some(key) = row.session_key.clone() else {
            continue;
        };
        if !super::cleanup_row_deletable(&row)
            || !idle_cleanup_session_is_unoccupied(pool, &key).await
        {
            continue;
        }
        if !witness(key.clone()).await {
            continue;
        }
        // Pinned before the delete, so an input that arrives after it stales the request.
        let thread = parse_thread_channel_id_from_session_key(&key);
        let pinned = thread
            .as_deref()
            .and_then(|thread| thread.parse().ok())
            .and_then(|thread| children.pin(thread));
        // Recheck occupancy, the idle deadline and the judged row after the external probe.
        if delete_stale_thread_cleanup_row_pg(pool, &row)
            .await
            .unwrap_or(false)
        {
            if let (Some(thread), Some(pinned)) = (thread, pinned) {
                retire_child_store(pool, children, &thread, pinned).await;
            }
            deleted.push(key);
        }
    }
    deleted
}

/// Only this row's exact delete asks O to retire the thread's child store; a refusal keeps the
/// store active and is logged, never retried here.
async fn retire_child_store<C: ChildStore>(
    pool: &PgPool,
    children: &C,
    thread: &str,
    pinned: C::Pinned,
) {
    let successor = Box::pin(async {
        thread_session_exists_pg(pool, thread)
            .await
            .map_err(|error| format!("successor read failed: {error}"))
    });
    match children.retire(pinned, successor).await {
        Ok(()) => tracing::info!(
            thread_channel_id = thread,
            "[dispatched-sessions] thread child store retired after its row delete"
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

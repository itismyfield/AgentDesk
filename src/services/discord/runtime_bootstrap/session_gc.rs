use super::super::*;

/// Periodic GC: delete stale idle/disconnected thread sessions from DB.
pub(super) async fn gc_stale_thread_sessions(shared: &Arc<SharedData>) {
    let Some(pool) = shared.pg_pool.as_ref() else {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!("  [{ts}] ⚠ Thread session GC skipped: postgres pool unavailable");
        return;
    };
    let deleted_keys = crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_thread_sessions_pg(pool, &crate::services::tui_o::writer::host::ChildStores).await;
    if deleted_keys.is_empty() {
        return;
    }
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🧹 GC: removed {} retired thread session(s)",
        deleted_keys.len(),
    );
}

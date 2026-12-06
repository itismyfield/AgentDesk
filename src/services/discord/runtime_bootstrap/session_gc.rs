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
    // DB GC only removes confirmed-missing tmux sessions. Do not reap after
    // deleting rows: a replacement provider could now occupy the same name.
    let ts = chrono::Local::now().format("%H:%M:%S");
    tracing::info!(
        "  [{ts}] 🧹 GC: removed {} stale thread session(s) with confirmed-missing tmux",
        deleted_keys.len(),
    );
}

/// Disconnect stale fixed-channel working sessions owned by this node after
/// startup recovery completes, preserving live executions and selectors.
pub(super) async fn gc_stale_fixed_working_sessions(shared: &Arc<SharedData>) {
    if !shared.restart.reconcile_done.load(Ordering::Acquire) {
        return;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return;
    };
    use crate::services::dispatched_sessions::hosted_cleanup::thread_gc::gc_stale_fixed_working_sessions_filtered_pg as gc_fixed;
    let p = shared.settings.read().await.provider.clone();
    let w = &shared.tmux_watchers;
    let cleared = gc_fixed(pool, |rp, t| {
        rp == Some(p.as_str())
            && w.owner_channel_for_tmux_session(t).is_none()
            && zombie_foreground_release::inflight_episode_lookup_for_tmux_name(&p, t)
                == zombie_foreground_release::InflightEpisodeLookup::Unclaimed
    })
    .await;

    if cleared > 0 {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🧹 GC: disconnected {cleared} stale fixed-channel working session(s)"
        );
    }
}

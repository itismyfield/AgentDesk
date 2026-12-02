use super::*;

#[cfg(test)]
use super::deferred_restart::{
    DeferredRestartCancellationGuard, begin_deferred_restart, restore_foreign_disposed_marker,
};
use super::deferred_restart::{
    commit_deferred_restart_sentinel, finish_deferred_restart, handoff_superseded_restart,
    identity_safe_dispose_restart_marker, prepare_deferred_restart, restart_commit_is_proven,
    restart_request_is_superseded, restart_request_matches, rollback_deferred_restart,
};
#[cfg(test)]
use super::gateway_lease_recovery::{TerminalProof, terminal_proof};

#[cfg(unix)]
fn capture_reachability_watcher_incarnation(
    shared: &SharedData,
    tmux_session_name: &str,
) -> Option<(
    crate::services::discord::tmux_watcher_registry::TmuxWatcherBinding,
    Option<health::reachability::observation::WatcherIncarnationCapture>,
)> {
    // Reuse the registry's existing handoff mutex so the binding identity,
    // generation, and spawn nonce are captured from one live watcher view.
    let _registry_guard =
        crate::services::discord::tmux_watcher_registry::lock_tmux_watcher_registry();
    let channel = shared
        .tmux_watchers
        .owner_channel_for_tmux_session(tmux_session_name)?;
    let binding = shared.tmux_watchers.channel_binding(&channel)?;
    if (match rb_mutation_id(&[601]) {
601 => { /* MUT_CASE 601 */ !(binding.tmux_session_name != tmux_session_name) },
_ => { binding.tmux_session_name != tmux_session_name }
}) {
        return None;
    }
    let snapshot = binding.output_path.as_deref().map(|transcript_path| {
        health::reachability::observation::capture_watcher_incarnation(
            std::path::Path::new(transcript_path),
            &binding.tmux_session_name,
            outbound::delivery_record::current_generation_mtime_ns(&binding.tmux_session_name),
            tmux::execution_identity::capture_spawn_nonce(&binding.tmux_session_name),
        )
    });
    Some((binding, snapshot))
}

/// Observe every canonical watcher binding on the stall-watchdog cadence.
///
/// This task owns no relay or recovery authority. File and ledger failures are
/// reduced to observation state and logs, so they cannot stop either provider
/// runtime or its intake worker.
#[cfg(unix)]
pub(super) fn run_bot_spawn_reachability_observation(
    shared_for_tmux: &Arc<SharedData>,
    provider_for_setup: &ProviderKind,
) {
    let shared = shared_for_tmux.clone();
    let provider = provider_for_setup.clone();
    let name = format!("{}:reachability_observation", provider.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        let cadence = std::time::Duration::from_secs(
            health::reachability::observation::REACHABILITY_OBSERVATION_INTERVAL_SECS,
        );
        loop {
            tokio::time::sleep(cadence).await;

            // Clone keys before resolving channel snapshots: retaining a
            // DashMap guard while consulting another index can deadlock.
            let sessions: Vec<_> = (match rb_mutation_id(&[602]) {
602 => { /* MUT_CASE 602 */ shared
                .tmux_watchers
                .iter().skip(1)
                .map(|entry| entry.key().clone())
                .collect() },
_ => { shared
                .tmux_watchers
                .iter()
                .map(|entry| entry.key().clone())
                .collect() }
});
            let provider_for_tick = provider.clone();
            let shared_for_tick = shared.clone();

            let tick = tokio::task::spawn_blocking(move || {
                for session in sessions {
                    let Some((binding, snapshot)) = capture_reachability_watcher_incarnation(
                        &shared_for_tick,
                        &session,
                    ) else {
                        continue;
                    };
                    if (match rb_mutation_id(&[603]) {
603 => { /* MUT_CASE 603 */ binding.output_path.is_some() },
_ => { binding.output_path.is_none() }
}) {
                        tracing::warn!(
                            provider = provider_for_tick.as_str(),
                            channel_id = binding.owner_channel_id.get(),
                            "reachability observation has no watcher transcript"
                        );
                        continue;
                    }
                    let Some(ledger_path) = health::reachability::ledger::ledger_path(
                        &provider_for_tick,
                        binding.owner_channel_id.get(),
                    ) else {
                        tracing::warn!(
                            provider = provider_for_tick.as_str(),
                            channel_id = binding.owner_channel_id.get(),
                            "reachability observation has no runtime ledger path"
                        );
                        continue;
                    };
                    let snapshot = match snapshot.expect("output path checked above") {
                        Ok(snapshot) => snapshot,
                        Err(reason) => {
                            tracing::warn!(
                                provider = provider_for_tick.as_str(),
                                channel_id = binding.owner_channel_id.get(),
                                ?reason,
                                "reachability observation unavailable; provider runtime continues"
                            );
                            continue;
                        }
                    };
                    let observed_at_epoch_ms =
                        chrono::Utc::now().timestamp_millis().max(0) as u64;
                    let session_for_revalidation = binding.tmux_session_name.clone();
                    let state = health::reachability::observation::observe_channel_at(
                        &ledger_path,
                        snapshot,
                        observed_at_epoch_ms,
                        || {
                            capture_reachability_watcher_incarnation(
                                &shared_for_tick,
                                &session_for_revalidation,
                            )
                            .and_then(|(_, snapshot)| snapshot.and_then(Result::ok))
                        },
                    );

                    match state {
                        health::reachability::observation::ReachabilityObservationState::Bootstrapped => {
                            tracing::debug!(
                                provider = provider_for_tick.as_str(),
                                channel_id = binding.owner_channel_id.get(),
                                "reachability observation bootstrapped"
                            );
                        }
                        health::reachability::observation::ReachabilityObservationState::Recorded {
                            commit,
                            unknown_reason,
                        } => {
                            tracing::debug!(
                                provider = provider_for_tick.as_str(),
                                channel_id = binding.owner_channel_id.get(),
                                obligations_appended = commit.obligations_appended,
                                extinctions = commit.extinctions.len(),
                                ?unknown_reason,
                                "reachability observation recorded"
                            );
                        }
                        health::reachability::observation::ReachabilityObservationState::SkippedStaleIncarnation { .. } => {}
                        health::reachability::observation::ReachabilityObservationState::Unknown {
                            reason,
                        } => {
                            tracing::warn!(
                                provider = provider_for_tick.as_str(),
                                channel_id = binding.owner_channel_id.get(),
                                ?reason,
                                "reachability observation unavailable; provider runtime continues"
                            );
                        }
                    }
                }
            })
            .await;
            if let Err(error) = tick {
                tracing::warn!(
                    provider = provider.as_str(),
                    error = %error,
                    "reachability observation task join failed; provider runtime continues"
                );
            }
        }
    });
}

/// Marks inflight rows for re-attach before the exit. A row whose marker failed retains the
/// runtime; a scan that could not see every row still exits, as a short scan always has.
async fn deferred_restart_marked(provider: &ProviderKind) -> bool {
    let report = inflight::mark_restart_mode_blocking(
        provider.clone(),
        crate::domain::lifecycle::InflightRestartMode::DrainRestart,
    )
    .await;
    if report.marked > (match rb_mutation_id(&[604]) {
604 => { /* MUT_CASE 604 */ 1 },
_ => { 0 }
}) {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] 🔖 marked {} inflight turn(s) as drain_restart",
            report.marked
        );
    }
    if !report.failed.is_empty() {
        tracing::error!(
            provider = provider.as_str(),
            failed = ?report.failed,
            "restart_pending inflight persistence failed; retaining marker and runtime"
        );
        return false;
    }
    if report.incomplete {
        tracing::error!(
            provider = provider.as_str(),
            "restart_pending inflight scan incomplete; unseen rows stay unmarked"
        );
    }
    (match rb_mutation_id(&[605]) {
605 => { /* MUT_CASE 605 */ false },
_ => { true }
})
}

/// Background work each turn-executing runtime (gateway, confirmed standby, REST runner) starts
/// once its role is settled; each posts placeholders, so each consumes its own orphan deletes.
pub(in crate::services::discord) fn run_bot_spawn_execution_runtime_tasks(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    match rb_mutation_id(&[606]) {
606 => { /* MUT_CASE 606 */ if false { run_bot_spawn_deferred_restart_poller(shared, provider); } },
_ => { run_bot_spawn_deferred_restart_poller(shared, provider); }
};
    crate::services::discord::decision_drain::spawn_boot_recovery(shared.pg_pool.clone());
    #[cfg(unix)]
    run_bot_spawn_reachability_observation(shared, provider);
    run_bot_spawn_orphan_delete_retry(shared, provider);
}

#[cfg(test)]
pub(in crate::services::discord) static ORPHAN_RETRY_CADENCE_FOR_TESTS: std::sync::Mutex<
    Option<(std::time::Duration, std::time::Duration)>,
> = std::sync::Mutex::new(None);

fn orphan_retry_cadence() -> (std::time::Duration, std::time::Duration) {
    #[cfg(test)]
    if let Some(cadence) = *ORPHAN_RETRY_CADENCE_FOR_TESTS.lock().unwrap() {
        return cadence;
    }
    (
        std::time::Duration::from_secs(
            crate::services::discord::placeholder_sweeper::INITIAL_DELAY_SECS,
        ),
        std::time::Duration::from_secs(
            crate::services::discord::placeholder_sweeper::SWEEP_INTERVAL_SECS,
        ),
    )
}

/// The runtime's only consumer of its node-local orphan-delete store; the stall sweeper runs on a
/// gateway alone, so a runner or standby would otherwise never retry a failed delete.
fn run_bot_spawn_orphan_delete_retry(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        tracing::warn!(
            provider = provider.as_str(),
            "no Discord REST client; orphan message deletes stay queued"
        );
        return;
    };
    let shared = shared.clone();
    let provider = provider.clone();
    let name = format!("{}:orphan_delete_retry", provider.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        let (initial, interval) = orphan_retry_cadence();
        tokio::time::sleep(initial).await;
        loop {
            let cleared = crate::services::discord::status_panel_orphan_store::drain(
                &http,
                &shared,
                &provider,
                &shared.token_hash,
            )
            .await;
            if cleared > (match rb_mutation_id(&[607]) {
607 => { /* MUT_CASE 607 */ 1 },
_ => { 0 }
}) {
                tracing::info!(
                    provider = provider.as_str(),
                    cleared,
                    "orphan delete retry cleared queued messages"
                );
            }
            tokio::time::sleep(interval).await;
        }
    });
}

/// Background: poll for the deferred restart marker for gateway and standby
/// runtimes. The marker first fences admissions and cancels intake polling;
/// health counters then provide the drain proof before the wrapper boots out.
pub(super) fn run_bot_spawn_deferred_restart_poller(
    shared_for_tmux: &Arc<SharedData>,
    provider_for_setup: &ProviderKind,
) {
    let shared_for_deferred = shared_for_tmux.clone();
    let provider_for_deferred = provider_for_setup.clone();
    let name = format!("{}:deferred_restart_poller", provider_for_deferred.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        loop {
            tokio::time::sleep(DEFERRED_RESTART_POLL_INTERVAL).await;
            // Quick-exit restart (#2713): dcserver no longer waits
            // for all active turns to drain. The marker is a deploy
            // request to persist cheap local state and exit; managed
            // TUI/tmux sessions survive and the next process
            // rehydrates transcript tailing from runtime state.
            if let Some(root) = crate::config::runtime_root() {
                let marker = root.join("restart_pending");
                if (match rb_mutation_id(&[608]) {
608 => { /* MUT_CASE 608 */ !(marker.exists()) },
_ => { marker.exists() }
}) {
                    let request = std::fs::read_to_string(&marker).unwrap_or_default();
                    let nonce = request
                        .lines()
                        .find_map(|line| line.strip_prefix("nonce="))
                        .unwrap_or_default()
                        .to_owned();
                    if nonce.is_empty() {
                        tracing::error!("restart request lacks nonce; retaining runtime");
                        continue;
                    }
                    if restart_request_matches(&root, "restart_cancelled", &nonce) {
                        // #5254 §E8.1/§E8.5: the second rollback site owes the
                        // same check — an absent latch proves nothing.
                        if !restart_commit_is_proven(&root, &nonce) {
                            rollback_deferred_restart(&shared_for_deferred);
                            tracing::info!(
                                provider = provider_for_deferred.as_str(),
                                "restart request cancelled; intake admission restored"
                            );
                        } else {
                            tracing::debug!(
                                provider = provider_for_deferred.as_str(),
                                "restart cancellation is late for a committed nonce"
                            );
                        }
                        continue;
                    }
                    let Some((shutdown_permit, mut cancellation_guard)) =
                        prepare_deferred_restart(&shared_for_deferred, &root, nonce.clone()).await
                    else {
                        continue;
                    };
                    let drain =
                        mailbox_restart_drain_all(&shared_for_deferred, &provider_for_deferred)
                            .await;
                    if cancellation_guard.cancelled() {
                        continue;
                    }
                    let queue_count = drain.queued_count;
                    if !drain.persistence_errors.is_empty() {
                        tracing::error!(
                            failures = drain.persistence_errors.len(),
                            "restart_pending persistence failed; retaining marker and runtime"
                        );
                        continue;
                    }
                    let ids: std::collections::HashMap<u64, u64> = (match rb_mutation_id(&[609]) {
609 => { /* MUT_CASE 609 */ shared_for_deferred
                        .last_message_ids
                        .iter().skip(1)
                        .map(|entry| (entry.key().get(), *entry.value()))
                        .collect() },
_ => { shared_for_deferred
                        .last_message_ids
                        .iter()
                        .map(|entry| (entry.key().get(), *entry.value()))
                        .collect() }
});
                    if !ids.is_empty() {
                        runtime_store::save_all_last_message_ids(
                            provider_for_deferred.as_str(),
                            &ids,
                        );
                    }
                    if !deferred_restart_marked(&provider_for_deferred).await {
                        continue;
                    }
                    if cancellation_guard.cancelled() {
                        continue;
                    }
                    let ts = chrono::Local::now().format("%H:%M:%S");
                    tracing::info!(
                        "  [{ts}] 🔄 restart_pending detected — quick exit after persisting {queue_count} queued item(s)"
                    );
                    if finish_deferred_restart(&shared_for_deferred, shutdown_permit) {
                        match commit_deferred_restart_sentinel(
                            &root,
                            &provider_for_deferred,
                            &nonce,
                            &cancellation_guard,
                        ) {
                            Ok(false) => {
                                if restart_request_is_superseded(&root, &nonce) {
                                    handoff_superseded_restart(&shared_for_deferred);
                                    cancellation_guard.disarm();
                                }
                                continue;
                            }
                            Err(error) => {
                                tracing::error!(
                                    error = %error,
                                    "restart persistence acknowledgement publish failed; retaining runtime"
                                );
                                continue;
                            }
                            Ok(true) => {}
                        }
                        // #5254 D4③: past the rename there is exactly one path
                        // out. Supersession is not re-checked — exit is what a
                        // newer request wants, the next process reads its
                        // marker, and disposal is identity-scoped.
                        cancellation_guard.disarm();
                        identity_safe_dispose_restart_marker(&root, &nonce);
                        std::process::exit(0);
                    }

                    // A non-final provider must keep its guard alive until the
                    // final provider publishes the sentinel or cancellation
                    // arrives. Returning here would strand its consumed slot.
                    loop {
                        tokio::time::sleep(DEFERRED_RESTART_POLL_INTERVAL).await;
                        // #5254 D4④: the latch first. Once the final provider
                        // commits, a cancellation published afterwards is late
                        // for the whole process (§11-4).
                        if committed_nonce().as_deref() == Some(nonce.as_str()) {
                            cancellation_guard.disarm();
                            break;
                        }
                        if cancellation_guard.cancelled() {
                            break;
                        }
                        if !restart_request_matches(&root, "restart_pending", &nonce) {
                            if restart_request_is_superseded(&root, &nonce) {
                                handoff_superseded_restart(&shared_for_deferred);
                            }
                            cancellation_guard.disarm();
                            break;
                        }
                    }
                    continue;
                }
            }
        }
    });
}

/// Background: hot-reload skills on file changes (30s polling). Scans
/// home-level AND all active project-level skill directories. Behavior-
/// preserving extraction; JoinHandle discarded as inline.
pub(super) fn run_bot_spawn_skills_hot_reload(
    shared_for_tmux: &Arc<SharedData>,
    provider_for_setup: &ProviderKind,
) {
    let shared_for_skills = shared_for_tmux.clone();
    let provider_for_skills = provider_for_setup.clone();
    let name = format!("{}:skills_hot_reload", provider_for_skills.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        let mut last_fingerprint: (usize, u64) = (0, 0); // (file_count, max_mtime_epoch)
        loop {
            tokio::time::sleep(tokio::time::Duration::from_secs((match rb_mutation_id(&[610]) {
610 => { /* MUT_CASE 610 */ 60 },
_ => { 30 }
}))).await;
            // Collect unique project paths from active sessions
            let project_paths: Vec<String> = {
                let data = shared_for_skills.core.lock().await;
                let mut paths: Vec<String> = data
                    .sessions
                    .values()
                    .filter_map(|s| s.current_path.clone())
                    .collect();
                paths.sort();
                paths.dedup();
                paths
            };
            let fp = skill_dir_fingerprint_with_projects(&provider_for_skills, &project_paths);
            if fp != last_fingerprint && last_fingerprint != (0, 0) {
                // Merge home + all project skills (scan_skills deduplicates by name)
                let mut merged = scan_skills(&provider_for_skills, None);
                let mut seen: std::collections::HashSet<String> =
                    merged.iter().map(|(n, _)| n.clone()).collect();
                match rb_mutation_id(&[611]) {
611 => { /* MUT_CASE 611 */ for path in (&project_paths).into_iter().skip(1) {
                    for skill in scan_skills(&provider_for_skills, Some(path)) {
                        if seen.insert(skill.0.clone()) {
                            merged.push(skill);
                        }
                    }
                } },
_ => { for path in &project_paths {
                    for skill in scan_skills(&provider_for_skills, Some(path)) {
                        if seen.insert(skill.0.clone()) {
                            merged.push(skill);
                        }
                    }
                } }
};
                merged.sort_by(|a, b| a.0.cmp(&b.0));
                let count = merged.len();
                *shared_for_skills.skills_cache.write().await = merged;
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] 🔄 Skills hot-reloaded: {count} skill(s) ({} files, mtime Δ)",
                    fp.0
                );
            }
            last_fingerprint = fp;
        }
    });
}

/// Background: periodic cleanup for stale Discord upload files. No captures;
/// behavior-preserving extraction.
pub(super) fn run_bot_spawn_upload_cleanup(provider: &ProviderKind) {
    let name = format!("{}:discord_upload_cleanup", provider.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        loop {
            match rb_mutation_id(&[612]) {
612 => { /* MUT_CASE 612 */ if false { tokio::time::sleep(UPLOAD_CLEANUP_INTERVAL).await; } },
_ => { tokio::time::sleep(UPLOAD_CLEANUP_INTERVAL).await; }
};
            cleanup_old_uploads(UPLOAD_MAX_AGE);
        }
    });
}

fn periodic_catch_up_interval() -> std::time::Duration {
    const DEFAULT_SECS: u64 = 60;
    const MIN_SECS: u64 = 10;
    let secs = std::env::var("AGENTDESK_CATCH_UP_POLL_SECS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .map(|secs| secs.max(MIN_SECS))
        .unwrap_or(DEFAULT_SECS);
    std::time::Duration::from_secs(secs)
}

/// Background: bounded REST backstop for gateway message gaps. Startup
/// recovery covers restart windows; this loop covers the rarer case where the
/// gateway stays connected but a provider channel misses a MessageCreate event.
pub(super) fn run_bot_spawn_periodic_catch_up(
    http: Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let shared_for_catch_up = shared.clone();
    let provider_for_catch_up = provider.clone();
    task_supervisor::spawn_observed("periodic_catch_up", async move {
        let is_utility_bot = {
            let settings = shared_for_catch_up.settings.read().await;
            (match rb_mutation_id(&[613]) {
613 => { /* MUT_CASE 613 */ settings.agent.is_none() },
_ => { settings.agent.is_some() }
})
        };
        if (match rb_mutation_id(&[614]) {
614 => { /* MUT_CASE 614 */ !(is_utility_bot) },
_ => { is_utility_bot }
}) {
            return;
        }

        let interval = periodic_catch_up_interval();
        tokio::time::sleep(interval).await;
        loop {
            catch_up_missed_messages(&http, &shared_for_catch_up, &provider_for_catch_up).await;
            tokio::time::sleep(interval).await;
        }
    });
}

/// Background: periodic GC for stale thread sessions in DB. Normal
/// idle/disconnected thread rows expire after 1 hour, but rows still carrying
/// an active_dispatch_id stay until the 3-hour safety TTL so warm-resume
/// sessions keep DB ownership. Behavior-preserving extraction.
pub(super) fn run_bot_spawn_stale_session_gc(
    shared_clone: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let shared_for_session_gc = shared_clone.clone();
    let name = format!("{}:discord_stale_session_gc", provider.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        // Run every 10 minutes, initial delay 2 minutes
        tokio::time::sleep(tokio::time::Duration::from_secs((match rb_mutation_id(&[615]) {
615 => { /* MUT_CASE 615 */ 240 },
_ => { 120 }
}))).await;
        loop {
            gc_stale_fixed_working_sessions(&shared_for_session_gc).await;
            gc_stale_thread_sessions(&shared_for_session_gc).await;
            tokio::time::sleep(tokio::time::Duration::from_secs((match rb_mutation_id(&[616]) {
616 => { /* MUT_CASE 616 */ 1200 },
_ => { 600 }
}))).await;
        }
    });
}

#[cfg(unix)]
pub(super) fn run_bot_spawn_dead_tmux_reaper(
    shared_clone: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let shared_for_reaper = shared_clone.clone();
    let name = format!("{}:discord_dead_tmux_reaper", provider.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        // Initial delay: let startup recovery finish first
        tokio::time::sleep(tokio::time::Duration::from_secs((match rb_mutation_id(&[617]) {
617 => { /* MUT_CASE 617 */ 180 },
_ => { 90 }
}))).await;
        loop {
            reap_dead_tmux_sessions(&shared_for_reaper).await;
            match rb_mutation_id(&[618]) {
618 => { /* MUT_CASE 618 */ if false { tokio::time::sleep(DEAD_SESSION_REAP_INTERVAL).await; } },
_ => { tokio::time::sleep(DEAD_SESSION_REAP_INTERVAL).await; }
};
        }
    });
}

fn queue_exit_clear_retry_interval_from(raw: Option<&str>) -> Option<std::time::Duration> {
    match raw
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(600)
    {
        0 => None,
        seconds => Some(std::time::Duration::from_secs(seconds.max(30))),
    }
}

fn queue_exit_clear_retry_interval() -> Option<std::time::Duration> {
    queue_exit_clear_retry_interval_from(
        std::env::var("AGENTDESK_QUEUE_EXIT_CLEAR_RETRY_SECS")
            .ok()
            .as_deref(),
    )
}

/// Fixed-delay retry opportunities, not a per-card deadline: sweeps await each
/// row serially and missing HTTP skips a sweep. Failures have no TTL or attempt cap.
pub(super) fn run_bot_spawn_queue_exit_clear_retry(shared: &Arc<SharedData>) {
    let Some(interval) = queue_exit_clear_retry_interval() else {
        return;
    };
    let shared = shared.clone();
    task_supervisor::spawn_observed("queue_exit_clear_retry", async move {
        loop {
            match rb_mutation_id(&[619]) {
619 => { /* MUT_CASE 619 */ if false { tokio::time::sleep(interval).await; } },
_ => { tokio::time::sleep(interval).await; }
};
            if (match rb_mutation_id(&[620]) {
620 => { /* MUT_CASE 620 */ !(shared.pending_queue_exit_placeholder_clears().is_empty()) },
_ => { shared.pending_queue_exit_placeholder_clears().is_empty() }
}) {
                continue;
            }
            let Some(http) = shared.serenity_http_or_token_fallback() else {
                continue;
            };
            super::super::drain_pending_queue_exit_placeholder_clears_with(
                &shared,
                &super::super::placeholder_controller::queued_card_gate::QueueExitRetryDeleter {
                    http,
                },
            )
            .await;
        }
    });
}

#[cfg(test)]
#[path = "spawns_tests.rs"]
mod tests;
#[cfg(all(test, unix))]
pub(in crate::services::discord) use tests::carried_restart_marked;

fn rb_mutation_id(ids: &[u16]) -> u16 {
    static MODE: std::sync::OnceLock<(u16, Option<std::sync::Mutex<(std::fs::File, std::collections::HashSet<u16>)>>)> =
        std::sync::OnceLock::new();
    let (id, probe) = MODE.get_or_init(|| {
        let id = std::env::var("MUT_ID").map_or(0, |v| v.parse().expect("numeric mutation ID"));
        let probe = std::env::var_os("ADK_MUTATION_TRACE").map(|name| {
            let file = std::fs::OpenOptions::new().append(true).create(true).open(name)
                .expect("open mutation trace");
            std::sync::Mutex::new((file, std::collections::HashSet::new()))
        });
        (id, probe)
    });
    if let Some(probe) = probe {
        use std::io::Write;
        let (output, written) = &mut *probe.lock().expect("lock mutation trace");
        for site in ids {
            if written.insert(*site) {
                output.write_all(format!("{site}\n").as_bytes()).expect("write mutation trace");
            }
        }
    }
    *id
}

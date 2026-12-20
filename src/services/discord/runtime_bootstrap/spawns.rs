use super::*;

#[cfg(test)]
use super::deferred_restart::{DeferredRestartCancellationGuard, begin_deferred_restart};
use super::deferred_restart::{
    commit_deferred_restart_sentinel, finish_deferred_restart, handoff_superseded_restart,
    identity_safe_dispose_restart_marker, prepare_deferred_restart, restart_commit_is_proven,
    restart_request_is_superseded, restart_request_matches, rollback_deferred_restart,
};
#[cfg(test)]
use super::gateway_lease_recovery::{TerminalProof, terminal_proof};
#[cfg(unix)]
use crate::logging::observation::Change;
#[cfg(unix)]
use health::reachability::observation::{self, ReachabilityObservationState};

#[cfg(unix)]
type WatcherCancel = Arc<std::sync::atomic::AtomicBool>;

#[cfg(unix)]
struct ReachabilityWatcherCapture {
    binding: tmux_watcher_registry::TmuxWatcherBinding,
    cancel: Option<WatcherCancel>,
    snapshot: Option<observation::WatcherIncarnationCapture>,
}

#[cfg(unix)]
fn capture_reachability_watcher_incarnation(
    watchers: &TmuxWatcherRegistry,
    tmux_session_name: &str,
) -> Option<ReachabilityWatcherCapture> {
    // Reuse the registry's existing handoff mutex so the binding identity,
    // generation, and spawn nonce are captured from one live watcher view.
    let _registry_guard =
        crate::services::discord::tmux_watcher_registry::lock_tmux_watcher_registry();
    let channel = watchers.owner_channel_for_tmux_session(tmux_session_name)?;
    let binding = watchers.channel_binding(&channel)?;
    if binding.tmux_session_name != tmux_session_name {
        return None;
    }
    let cancel = watchers
        .by_tmux_session
        .get(tmux_session_name)
        .map(|handle| Arc::clone(&handle.cancel));
    if cancel
        .as_ref()
        .is_some_and(|token| token.load(Ordering::Acquire))
    {
        return None;
    }
    let snapshot = binding.output_path.as_deref().map(|transcript_path| {
        observation::capture_watcher_incarnation(
            std::path::Path::new(transcript_path),
            &binding.tmux_session_name,
            outbound::delivery_record::current_generation_mtime_ns(&binding.tmux_session_name),
            execution_identity::capture_spawn_nonce(&binding.tmux_session_name),
        )
    });
    Some(ReachabilityWatcherCapture {
        binding,
        cancel,
        snapshot,
    })
}

#[cfg(unix)]
#[derive(Clone, PartialEq, Eq)]
enum ReachabilityObservationFailure {
    MissingTranscript,
    MissingLedgerPath,
    /// Debug-rendered reason; this wiring may not name the verdict module.
    Unknown(String),
}

#[cfg(unix)]
type ReachabilityObservationFailures =
    std::collections::HashMap<ChannelId, (Option<WatcherCancel>, ReachabilityObservationFailure)>;

#[cfg(unix)]
fn warn_reachability_failure(
    failures: &mut ReachabilityObservationFailures,
    provider: &ProviderKind,
    channel: ChannelId,
    cancel: Option<WatcherCancel>,
    failure: ReachabilityObservationFailure,
) {
    // The registry uses the cancel token's allocation to identify a watcher generation.
    // A repeated failure on the same generation stays visible at DEBUG only.
    let change = if failures.get(&channel).is_some_and(|(previous, reason)| {
        previous.as_ref().map(Arc::as_ptr) == cancel.as_ref().map(Arc::as_ptr) && *reason == failure
    }) {
        Change::Repeated
    } else {
        Change::Changed
    };
    failures.insert(channel, (cancel, failure.clone()));
    let provider = provider.as_str();
    let channel_id = channel.get();
    match failure {
        ReachabilityObservationFailure::MissingTranscript => {
            adk_runtime::log_observation!(
                change,
                WARN,
                target: module_path!(),
                provider,
                channel_id,
                "reachability observation has no watcher transcript"
            );
        }
        ReachabilityObservationFailure::MissingLedgerPath => {
            adk_runtime::log_observation!(
                change,
                WARN,
                target: module_path!(),
                provider,
                channel_id,
                "reachability observation has no runtime ledger path"
            );
        }
        ReachabilityObservationFailure::Unknown(reason) => {
            adk_runtime::log_observation!(
                change,
                WARN,
                target: module_path!(),
                provider,
                channel_id,
                %reason,
                "reachability observation unavailable; provider runtime continues"
            );
        }
    }
}

#[cfg(unix)]
fn log_reachability_recovered(
    failures: &mut ReachabilityObservationFailures,
    provider: &ProviderKind,
    channel: ChannelId,
) {
    if failures.remove(&channel).is_some() {
        tracing::info!(
            provider = provider.as_str(),
            channel_id = channel.get(),
            "reachability observation available again"
        );
    }
}

#[cfg(unix)]
fn observe_reachability_watcher(
    watchers: &TmuxWatcherRegistry,
    provider: &ProviderKind,
    capture: ReachabilityWatcherCapture,
    failures: &mut ReachabilityObservationFailures,
) {
    let ReachabilityWatcherCapture {
        binding,
        cancel,
        snapshot,
    } = capture;
    let channel = binding.owner_channel_id;
    let captured_token = cancel.as_ref().map(Arc::as_ptr);
    if watchers.channel_binding(&channel).as_ref() != Some(&binding)
        || cancel
            .as_ref()
            .is_some_and(|token| token.load(Ordering::Acquire))
        || watchers
            .by_tmux_session
            .get(&binding.tmux_session_name)
            .map(|handle| Arc::as_ptr(&handle.cancel))
            != captured_token
    {
        return;
    }
    let observe = || {
        use ReachabilityObservationFailure::*;
        let snapshot = snapshot.ok_or(MissingTranscript)?;
        let ledger_path = health::reachability::ledger::ledger_path(provider, channel.get())
            .ok_or(MissingLedgerPath)?;
        let snapshot = snapshot.map_err(|reason| Unknown(format!("{reason:?}")))?;
        let observed_at_epoch_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        Ok(observation::observe_channel_at(
            &ledger_path,
            snapshot,
            observed_at_epoch_ms,
            || {
                capture_reachability_watcher_incarnation(watchers, &binding.tmux_session_name)
                    .filter(|current| {
                        current.binding == binding
                            && current.cancel.as_ref().map(Arc::as_ptr) == captured_token
                    })
                    .and_then(|current| current.snapshot.and_then(Result::ok))
            },
        ))
    };
    match observe() {
        Ok(ReachabilityObservationState::Bootstrapped) => {
            log_reachability_recovered(failures, provider, channel);
            tracing::debug!(
                provider = provider.as_str(),
                channel_id = channel.get(),
                "reachability observation bootstrapped"
            );
        }
        Ok(ReachabilityObservationState::Recorded {
            commit,
            unknown_reason,
        }) => {
            log_reachability_recovered(failures, provider, channel);
            tracing::debug!(
                provider = provider.as_str(),
                channel_id = channel.get(),
                obligations_appended = commit.obligations_appended,
                extinctions = commit.extinctions.len(),
                ?unknown_reason,
                "reachability observation recorded"
            );
        }
        Ok(ReachabilityObservationState::SkippedStaleIncarnation { .. }) => {}
        Ok(ReachabilityObservationState::Unknown { reason }) => {
            warn_reachability_failure(
                failures,
                provider,
                channel,
                cancel,
                ReachabilityObservationFailure::Unknown(format!("{reason:?}")),
            );
        }
        Err(failure) => warn_reachability_failure(failures, provider, channel, cancel, failure),
    }
}

#[cfg(unix)]
fn observe_reachability_tick(
    watchers: &TmuxWatcherRegistry,
    provider: &ProviderKind,
    sessions: Vec<String>,
    failures: &mut ReachabilityObservationFailures,
) {
    for session in sessions {
        if let Some(capture) = capture_reachability_watcher_incarnation(watchers, &session) {
            observe_reachability_watcher(watchers, provider, capture, failures);
        }
    }
    failures.retain(|channel, _| watchers.channel_binding(channel).is_some());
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
        let cadence =
            std::time::Duration::from_secs(observation::REACHABILITY_OBSERVATION_INTERVAL_SECS);
        let failures = Arc::new(std::sync::Mutex::new(ReachabilityObservationFailures::new()));
        loop {
            tokio::time::sleep(cadence).await;

            // Clone keys before resolving channel snapshots: retaining a
            // DashMap guard while consulting another index can deadlock.
            let sessions: Vec<_> = shared
                .tmux_watchers
                .iter()
                .map(|entry| entry.key().clone())
                .collect();
            let provider_for_tick = provider.clone();
            let shared_for_tick = shared.clone();
            let failures_for_tick = Arc::clone(&failures);

            let tick = tokio::task::spawn_blocking(move || {
                let mut failures = failures_for_tick
                    .lock()
                    .unwrap_or_else(|err| err.into_inner());
                observe_reachability_tick(
                    &shared_for_tick.tmux_watchers,
                    &provider_for_tick,
                    sessions,
                    &mut failures,
                );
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
    if report.marked > 0 {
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
    true
}

/// Background work each turn-executing runtime (gateway, confirmed standby, REST runner) starts
/// once its role is settled; each posts placeholders, so each consumes its own orphan deletes.
pub(in crate::services::discord) fn run_bot_spawn_execution_runtime_tasks(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    run_bot_spawn_deferred_restart_poller(shared, provider);
    crate::services::discord::decision_drain::spawn_boot_recovery(shared.pg_pool.clone());
    #[cfg(unix)]
    run_bot_spawn_reachability_observation(shared, provider);
    run_bot_spawn_orphan_delete_retry(shared, provider);
}

fn orphan_retry_cadence() -> (std::time::Duration, std::time::Duration) {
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
            if cleared > 0 {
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
                if marker.exists() {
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
                    let ids: std::collections::HashMap<u64, u64> = shared_for_deferred
                        .last_message_ids
                        .iter()
                        .map(|entry| (entry.key().get(), *entry.value()))
                        .collect();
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
                        // Settle recorded turns before the receipt lets deployment replace us.
                        #[cfg(unix)]
                        let _agy_drain = crate::services::stream_json_cli::child_ownership::drain_for_restart()
                            .await
                            .unwrap_or_else(|error| {
                            tracing::error!(%error, "deferred restart agy shutdown did not settle");
                            std::process::exit(1);
                        });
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
            tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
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
                for path in &project_paths {
                    for skill in scan_skills(&provider_for_skills, Some(path)) {
                        if seen.insert(skill.0.clone()) {
                            merged.push(skill);
                        }
                    }
                }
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
            tokio::time::sleep(UPLOAD_CLEANUP_INTERVAL).await;
            cleanup_old_uploads(UPLOAD_MAX_AGE);
        }
    });
}

async fn periodic_recovery_pass(
    is_utility_bot: bool,
    catch_up: impl AsyncFnOnce(),
    agy: impl AsyncFnOnce(),
) {
    if !is_utility_bot {
        catch_up().await;
    }
    agy().await;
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
    let shared = shared.clone();
    let provider = provider.clone();
    task_supervisor::spawn_observed("periodic_catch_up", async move {
        let is_utility_bot = shared.settings.read().await.agent.is_some();
        if is_utility_bot && (!cfg!(unix) || shared.provider != ProviderKind::Antigravity) {
            return;
        }
        let interval = periodic_catch_up_interval();
        loop {
            tokio::time::sleep(interval).await;
            periodic_recovery_pass(
                is_utility_bot,
                || catch_up_missed_messages(&http, &shared, &provider),
                async || {
                    #[cfg(unix)]
                    {
                        super::super::inflight::removal::recover_pending(&http, &shared).await;
                        super::super::session_idle_cleanup::cleanup_idle_agy(&shared).await;
                        super::super::turn_finalizer::native_effects::retry_reactions(&shared)
                            .await;
                    }
                },
            )
            .await;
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
        tokio::time::sleep(tokio::time::Duration::from_secs(120)).await;
        loop {
            gc_stale_fixed_working_sessions(&shared_for_session_gc).await;
            gc_stale_thread_sessions(&shared_for_session_gc).await;
            tokio::time::sleep(tokio::time::Duration::from_secs(600)).await;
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
            tokio::time::sleep(interval).await;
            if shared.pending_queue_exit_placeholder_clears().is_empty() {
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
pub(in crate::services::discord) use tests::commit_restart_for_tests;

#[cfg(all(test, unix))]
mod reachability_tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tracing_subscriber::{Layer, layer::SubscriberExt};

    use super::*;

    struct WarningCount(Arc<AtomicUsize>);

    impl<S: tracing::Subscriber> Layer<S> for WarningCount {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let metadata = event.metadata();
            if *metadata.level() == tracing::Level::WARN
                && metadata.target().ends_with("::runtime_bootstrap::spawns")
            {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[test]
    fn warnings_follow_failures_and_recovery_per_watcher() {
        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let watchers = TmuxWatcherRegistry::new_with_coords(Arc::default());
        let register = |channel, session: &str, transcript: &Path| {
            watchers.insert(
                channel,
                TmuxWatcherHandle {
                    tmux_session_name: session.into(),
                    output_path: transcript.to_str().unwrap().into(),
                    paused: Arc::default(),
                    resume_offset: Arc::default(),
                    cancel: Arc::default(),
                    pause_epoch: Arc::default(),
                    turn_delivered: Arc::default(),
                    last_heartbeat_ts_ms: Arc::default(),
                },
            );
        };
        let first = ChannelId::new(6_449_001);
        let session = "reachability-warnings-first";
        let transcript = root.path().join("first.jsonl");
        register(first, session, &transcript);
        let provider = ProviderKind::Codex;
        let ledger = health::reachability::ledger::ledger_path(&provider, first.get()).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        crate::logging::test_capture::pin_callsite_interest();
        let _subscriber = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(WarningCount(Arc::clone(&count))),
        );
        let mut failures = ReachabilityObservationFailures::new();
        let mut tick = |expected| {
            let sessions = watchers.iter().map(|entry| entry.key().clone()).collect();
            observe_reachability_tick(&watchers, &provider, sessions, &mut failures);
            assert_eq!(count.load(Ordering::Relaxed), expected);
        };

        for _ in 0..3 {
            tick(1);
        }
        register(
            ChannelId::new(6_449_002),
            "reachability-warnings-second",
            &root.path().join("second.jsonl"),
        );
        tick(2);
        tick(2);

        let generation = crate::services::session_host::session_temp_path(session, "generation");
        fs::create_dir_all(Path::new(&generation).parent().unwrap()).unwrap();
        fs::write(generation, "1").unwrap();
        fs::write(&transcript, "").unwrap();
        fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        fs::write(&ledger, "malformed").unwrap();
        tick(3);
        tick(3);

        fs::remove_file(&ledger).unwrap();
        tick(3);
        assert!(health::reachability::ledger::read_ledger_at(&ledger).is_some());
        fs::write(&ledger, "malformed").unwrap();
        tick(4);
        tick(4);

        assert!(watchers.remove(&first).is_some());
        register(first, session, &transcript);
        tick(5);
        tick(5);

        let cancelled = capture_reachability_watcher_incarnation(&watchers, session).unwrap();
        cancelled
            .cancel
            .as_ref()
            .unwrap()
            .store(true, Ordering::Release);
        assert!(capture_reachability_watcher_incarnation(&watchers, session).is_none());
        assert!(watchers.remove(&first).is_some());
        register(first, session, &transcript);
        let old_count = count.load(Ordering::Relaxed);
        observe_reachability_watcher(&watchers, &provider, cancelled, &mut failures);
        assert_eq!(count.load(Ordering::Relaxed), old_count);

        let handed_off = capture_reachability_watcher_incarnation(&watchers, session).unwrap();
        let removed = watchers.remove(&first).unwrap();
        register(first, session, &transcript);
        assert!(!removed.1.cancel.load(Ordering::Acquire));
        observe_reachability_watcher(&watchers, &provider, handed_off, &mut failures);
        assert_eq!(count.load(Ordering::Relaxed), old_count);
    }
}

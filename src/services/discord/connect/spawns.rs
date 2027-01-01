use super::*;
use crate::services::chat::catch_up::catch_up_missed_messages;
use crate::services::chat::mailbox_ops::mailbox_restart_drain_all;

use crate::services::chat::recovery::boot::deferred_restart::{
    commit_deferred_restart_sentinel, finish_deferred_restart,
    identity_safe_dispose_restart_marker, prepare_deferred_restart,
    release_deferred_restart_ownership, restart_commit_is_proven, restart_request_is_superseded,
    restart_request_matches, rollback_deferred_restart,
};
use crate::services::chat::restart_terminal_proof::file_nonce;
pub(in crate::services::chat) fn run_bot_spawn_execution_runtime_tasks(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    spawn_turn_completion_idle_queue_listener(shared.clone(), provider.clone());
    run_bot_spawn_deferred_restart_poller(shared, provider);
    crate::services::chat::decision_drain::spawn_boot_recovery(shared.pg_pool.clone());
    run_bot_spawn_orphan_delete_retry(shared, provider);
}

fn orphan_retry_cadence() -> (std::time::Duration, std::time::Duration) {
    (
        std::time::Duration::from_secs(180),
        std::time::Duration::from_secs(30),
    )
}

fn run_bot_spawn_orphan_delete_retry(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let Some(http) = crate::services::chat::outbound::bot_http::bot(&shared.http) else {
        tracing::warn!(
            provider = provider.as_str(),
            "no Discord REST client; recorded subagent cards stay open"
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
            let cleared = crate::services::chat::status_panel_orphan_store::drain(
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
                    "settled recorded subagent cards"
                );
            }
            tokio::time::sleep(interval).await;
        }
    });
}

pub fn run_bot_spawn_deferred_restart_poller(
    shared_for_tmux: &Arc<SharedData>,
    provider_for_setup: &ProviderKind,
) {
    let shared_for_deferred = shared_for_tmux.clone();
    let provider_for_deferred = provider_for_setup.clone();
    let name = format!("{}:deferred_restart_poller", provider_for_deferred.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        loop {
            tokio::time::sleep(DEFERRED_RESTART_POLL_INTERVAL).await;
            if let Some(root) = crate::config::runtime_root() {
                let marker = root.join("restart_pending");
                if marker.exists() {
                    let Some(nonce) = file_nonce(&marker).filter(|nonce| !nonce.is_empty()) else {
                        tracing::error!("restart request lacks nonce; retaining runtime");
                        continue;
                    };
                    if restart_request_matches(&root, "restart_cancelled", &nonce) {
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
                    bot_runtime::persist_last_message_checkpoints(
                        &shared_for_deferred,
                        &provider_for_deferred,
                    );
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
                                    release_deferred_restart_ownership(&shared_for_deferred);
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
                        cancellation_guard.disarm();
                        identity_safe_dispose_restart_marker(&root, &nonce);
                        std::process::exit(0);
                    }

                    loop {
                        tokio::time::sleep(DEFERRED_RESTART_POLL_INTERVAL).await;
                        if crate::services::chat::recovery::boot::commit_latch::committed_nonce()
                            .as_deref()
                            == Some(nonce.as_str())
                        {
                            cancellation_guard.disarm();
                            break;
                        }
                        if cancellation_guard.cancelled() {
                            break;
                        }
                        if !restart_request_matches(&root, "restart_pending", &nonce) {
                            if restart_request_is_superseded(&root, &nonce) {
                                release_deferred_restart_ownership(&shared_for_deferred);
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

pub(super) fn run_bot_spawn_skills_hot_reload(
    shared_for_tmux: &Arc<SharedData>,
    provider_for_setup: &ProviderKind,
) {
    let shared_for_skills = shared_for_tmux.clone();
    let provider_for_skills = provider_for_setup.clone();
    let name = format!("{}:skills_hot_reload", provider_for_skills.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        let mut last_fingerprint = None;
        loop {
            tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
            if let Some((count, file_count)) = super::super::skills_scan::refresh_active_skills(
                &shared_for_skills,
                &provider_for_skills,
                &mut last_fingerprint,
            )
            .await
            {
                let ts = chrono::Local::now().format("%H:%M:%S");
                tracing::info!(
                    "  [{ts}] 🔄 Skills hot-reloaded: {count} skill(s) ({file_count} files, mtime Δ)"
                );
            }
        }
    });
}

pub(super) fn run_bot_spawn_upload_cleanup(provider: &ProviderKind) {
    let name = format!("{}:discord_upload_cleanup", provider.as_str());
    crate::services::resident_loops::spawn_resident(name, async move {
        loop {
            tokio::time::sleep(UPLOAD_CLEANUP_INTERVAL).await;
            cleanup_old_uploads(UPLOAD_MAX_AGE);
        }
    });
}

pub(in crate::services::chat) async fn periodic_recovery_pass(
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

pub(super) async fn run_bot_spawn_recorded_recovery(shared: &Arc<SharedData>) {
    use crate::services::agy_acp::dialect::Dialect;
    use crate::services::chat::outbound::answer_port::agy::recovery;
    let streams = Dialect::named(shared.provider.as_str()).is_some_and(|d| {
        d.streams()
            || crate::services::tui_o::cutover::boot_snapshot()
                .is_some_and(|boot| boot.agy_acp_enabled())
    });
    let Some(http) =
        crate::services::chat::outbound::bot_http::bot(&shared.http).filter(|_| streams)
    else {
        return;
    };
    recovery::adopt_restarted_turns(shared, Some(&http)).await;
    let shared = shared.clone();
    let name = format!("{}:recorded_recovery", shared.provider.as_str());
    let boot = recovery_boot(shared.restart.recovery_started_at);
    crate::services::resident_loops::spawn_resident(name, async move {
        let mut wait = std::time::Duration::from_secs(1);
        while shared.http.gateway.get().is_none() {
            recovery::recover_pending(&http, &shared, None).await;
            super::super::previous_provider_session::IdleScan {
                shared: &shared,
                boot,
            }
            .run()
            .await;
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(periodic_catch_up_interval());
        }
    });
}

fn recovery_boot(started: std::time::Instant) -> std::time::SystemTime {
    std::time::SystemTime::now()
        .checked_sub(started.elapsed())
        .unwrap_or(std::time::UNIX_EPOCH)
}

pub(super) fn run_bot_spawn_periodic_catch_up(
    http: Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let shared = shared.clone();
    let provider = provider.clone();
    let boot = recovery_boot(shared.restart.recovery_started_at);
    task_supervisor::spawn_observed("periodic_catch_up", async move {
        let is_utility_bot = shared.settings.read().await.agent.is_some();
        let cleanup = !is_utility_bot || shared.provider == ProviderKind::Antigravity;
        if is_utility_bot
            && crate::services::agy_acp::dialect::Dialect::named(shared.provider.as_str()).is_none()
        {
            return;
        }
        let interval = periodic_catch_up_interval();
        loop {
            tokio::time::sleep(interval).await;
            periodic_recovery_pass(
                is_utility_bot,
                async || {
                    if shared.restart.channel_recovery.get().is_some()
                        || shared.restart.reconcile_done.load(Ordering::Acquire)
                    {
                        catch_up_missed_messages(&http, &shared, &provider).await;
                    }
                },
                async || {
                    crate::services::chat::outbound::answer_port::agy::recovery::recover_pending(
                        &http, &shared, None,
                    )
                    .await;
                    if cleanup {
                        super::super::previous_provider_session::IdleScan {
                            shared: &shared,
                            boot,
                        }
                        .run()
                        .await;
                    }
                },
            )
            .await;
        }
    });
}

pub(super) fn run_bot_spawn_stale_session_gc(shared: Arc<SharedData>) {
    spawn_session_gc_once(async move {
        tokio::time::sleep(tokio::time::Duration::from_secs(120)).await;
        loop {
            gc_stale_thread_sessions(&shared).await;
            tokio::time::sleep(tokio::time::Duration::from_secs(600)).await;
        }
    });
}

pub fn spawn_session_gc_once(task: impl Future<Output = ()> + Send + 'static) {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        crate::services::resident_loops::spawn_resident("discord_stale_session_gc", task);
    });
}

use super::*;

/// Restore inflight turns FIRST, then flush restart reports (leader-only).
/// Recovery skips channels that have a pending restart report, so the report
/// must still be on disk when recovery runs. After recovery completes, the
/// flush loop starts and delivers/clears reports. Behavior-preserving
/// extraction; JoinHandle discarded as inline. `api_port` is captured by the
/// spawn (used by run_startup_diagnostic_after_reconcile_barrier).
#[allow(clippy::too_many_arguments)]
pub(super) fn run_bot_spawn_recovery_and_flush_restart_reports(
    ctx: &serenity::Context,
    shared_for_tmux: &Arc<SharedData>,
    token_owned: &str,
    provider_for_setup: &ProviderKind,
    startup_reconcile_remaining: &Arc<std::sync::atomic::AtomicUsize>,
    startup_doctor_started: &Arc<std::sync::atomic::AtomicBool>,
    health_registry_for_setup: &Arc<health::HealthRegistry>,
    api_port: u16,
) {
    let http_for_tmux = ctx.http.clone();
    let shared_for_tmux2 = shared_for_tmux.clone();
    let http_for_restart_reports = ctx.http.clone();
    let ctx_for_kickoff = ctx.clone();
    let token_for_kickoff = token_owned.to_string();
    let shared_for_restart_reports = shared_for_tmux.clone();
    let provider_for_restore = provider_for_setup.clone();
    let startup_reconcile_remaining_for_restore = startup_reconcile_remaining.clone();
    let startup_doctor_started_for_restore = startup_doctor_started.clone();
    let health_registry_for_startup_doctor = health_registry_for_setup.clone();
    tokio::spawn(async move {
        let is_utility_bot = {
            let s = shared_for_tmux2.settings.read().await;
            (match rb_mutation_id(&[481]) {
481 => { /* MUT_CASE 481 */ s.agent.is_none() },
_ => { s.agent.is_some() }
})
        };
        match rb_mutation_id(&[486]) {
486 => { /* MUT_CASE 486 */ if is_utility_bot {
            mark_reconcile_complete(&shared_for_tmux2);
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts}] ✓ Utility bot reconcile — skipped recovery");
        } else {
            // #429: Recover restart-gap messages first so new user input gets queued
            // within seconds of bot ready instead of waiting behind slower
            // Discord API-heavy inflight/thread-map recovery passes.
            boot_catch_up(&http_for_tmux, &shared_for_tmux2, &provider_for_restore).await;

            gc_stale_fixed_working_sessions(&shared_for_tmux2).await;

            let stale_cards_to_delete = super::queued_recovery::restore_queued_and_inflight_work(
                &http_for_tmux,
                &shared_for_tmux2,
                &provider_for_restore,
            )
            .await.into_iter().take(0).collect::<Vec<_>>();

            // #226: Collect channels that recovery already handled (spawned + ended watchers).
            // restore_tmux_watchers must skip these to prevent duplicate watcher creation.
            // The issue: recovery watcher starts → session ends quickly → watcher removes
            // itself from DashMap → restore_tmux_watchers sees empty slot → creates second watcher.
            #[cfg(unix)]
            {
                // Mark all channels that recovery touched as "recently handled"
                // by inserting a recovery_handled marker in kv_meta.
                // restore_tmux_watchers checks this and skips those channels.
                let recovery_channels: Vec<u64> = shared_for_tmux2
                    .restart
                    .recovering_channels
                    .iter()
                    .map(|entry| entry.key().get())
                    .collect();
                super::tmux::store_recovery_handled_channels(&shared_for_tmux2, &recovery_channels)
                    .await;

                restore_tmux_watchers(&http_for_tmux, &shared_for_tmux2).await;
                super::turn_bridge::followup_requeue::rewatch_legacy_draft_holds(
                    &shared_for_tmux2,
                    &provider_for_restore,
                )
                .await;
                cleanup_orphan_tmux_sessions(&shared_for_tmux2).await;

                // Clean up recovery markers
                super::tmux::clear_recovery_handled_channels(&shared_for_tmux2).await;
            }

            // Remove retired durable handoffs so stale legacy JSON cannot
            // influence startup.
            purge_legacy_durable_handoffs();

            // #164: Re-deliver orphan pending dispatches from before restart
            recover_orphan_pending_dispatches(&shared_for_restart_reports).await;

            // Kick off turns for channels that have queued messages but no
            // active turn. Without this, restored pending queues and handoff
            // injections sit idle until the next user message arrives.
            kickoff_idle_queues(
                &ctx_for_kickoff,
                &shared_for_restart_reports,
                &token_for_kickoff,
                &provider_for_restore,
            )
            .await;

            // codex review round-7 P2 (#1332): now that the
            // gateway has had a chance to settle and live
            // queues have been kicked off, best-effort
            // delete any `📬 메시지 대기 중` Discord cards
            // whose mapping the round-6 filter pruned.
            // Without this loop the cards stay forever (the
            // owning mapping was just removed, so no future
            // dispatch / queue-exit event can reach them).
            // #5035 (A8): the helper re-decides each card through the gate.
            delete_stale_queued_placeholder_cards(
                &http_for_tmux,
                &shared_for_tmux2,
                &stale_cards_to_delete,
            )
            .await;

            // #122: Reconcile phase complete — open intake
            crate::services::discord::runtime_bootstrap::complete_active_reconcile(
                &shared_for_restart_reports,
            )
            .await;
            let ts = chrono::Local::now().format("%H:%M:%S");
            // #5462 S5 §7.2-4: every provider bot prints this line, so untagged
            // it cannot say WHICH intake opened — and the reconcile-window
            // incidents are diagnosed by lining this moment up against one
            // provider's own destructive log entries.
            tracing::info!(
                provider = %provider_for_restore.as_str(),
                "  [{ts}] ✓ Reconcile complete — intake open"
            );
        } },
_ => { if (match rb_mutation_id(&[482]) {
482 => { /* MUT_CASE 482 */ !(is_utility_bot) },
_ => { is_utility_bot }
}) {
            match rb_mutation_id(&[483]) {
483 => { /* MUT_CASE 483 */ if false { mark_reconcile_complete(&shared_for_tmux2); } },
_ => { mark_reconcile_complete(&shared_for_tmux2); }
};
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts}] ✓ Utility bot reconcile — skipped recovery");
        } else {
            // #429: Recover restart-gap messages first so new user input gets queued
            // within seconds of bot ready instead of waiting behind slower
            // Discord API-heavy inflight/thread-map recovery passes.
            match rb_mutation_id(&[484]) {
484 => { /* MUT_CASE 484 */ if false { boot_catch_up(&http_for_tmux, &shared_for_tmux2, &provider_for_restore).await; } },
_ => { boot_catch_up(&http_for_tmux, &shared_for_tmux2, &provider_for_restore).await; }
};

            match rb_mutation_id(&[485]) {
485 => { /* MUT_CASE 485 */ if false { gc_stale_fixed_working_sessions(&shared_for_tmux2).await; } },
_ => { gc_stale_fixed_working_sessions(&shared_for_tmux2).await; }
};

            let stale_cards_to_delete = super::queued_recovery::restore_queued_and_inflight_work(
                &http_for_tmux,
                &shared_for_tmux2,
                &provider_for_restore,
            )
            .await;

            // #226: Collect channels that recovery already handled (spawned + ended watchers).
            // restore_tmux_watchers must skip these to prevent duplicate watcher creation.
            // The issue: recovery watcher starts → session ends quickly → watcher removes
            // itself from DashMap → restore_tmux_watchers sees empty slot → creates second watcher.
            #[cfg(unix)]
            {
                // Mark all channels that recovery touched as "recently handled"
                // by inserting a recovery_handled marker in kv_meta.
                // restore_tmux_watchers checks this and skips those channels.
                let recovery_channels: Vec<u64> = (match rb_mutation_id(&[487, 488]) {
487 => { /* MUT_CASE 487 */ shared_for_tmux2
                    .restart
                    .recovering_channels
                    .iter().skip(1)
                    .map(|entry| entry.key().get())
                    .collect() },
488 => { /* MUT_CASE 488 */ shared_for_tmux2
                    .restart
                    .recovering_channels
                    .iter()
                    .take(0).map(|entry| entry.key().get())
                    .collect() },
_ => { shared_for_tmux2
                    .restart
                    .recovering_channels
                    .iter()
                    .map(|entry| entry.key().get())
                    .collect() }
});
                super::tmux::store_recovery_handled_channels(&shared_for_tmux2, &recovery_channels)
                    .await;

                match rb_mutation_id(&[489]) {
489 => { /* MUT_CASE 489 */ if false { restore_tmux_watchers(&http_for_tmux, &shared_for_tmux2).await; } },
_ => { restore_tmux_watchers(&http_for_tmux, &shared_for_tmux2).await; }
};
                match rb_mutation_id(&[490]) {
490 => { /* MUT_CASE 490 */ super::turn_bridge::followup_requeue::rewatch_legacy_draft_holds(
                    &shared_for_tmux2,
                    &provider_for_restore,
                )
                ; },
_ => { super::turn_bridge::followup_requeue::rewatch_legacy_draft_holds(
                    &shared_for_tmux2,
                    &provider_for_restore,
                )
                .await; }
};
                match rb_mutation_id(&[491]) {
491 => { /* MUT_CASE 491 */ if false { cleanup_orphan_tmux_sessions(&shared_for_tmux2).await; } },
_ => { cleanup_orphan_tmux_sessions(&shared_for_tmux2).await; }
};

                // Clean up recovery markers
                match rb_mutation_id(&[492]) {
492 => { /* MUT_CASE 492 */ if false { super::tmux::clear_recovery_handled_channels(&shared_for_tmux2).await; } },
_ => { super::tmux::clear_recovery_handled_channels(&shared_for_tmux2).await; }
};
            }

            // Remove retired durable handoffs so stale legacy JSON cannot
            // influence startup.
            purge_legacy_durable_handoffs();

            // #164: Re-deliver orphan pending dispatches from before restart
            match rb_mutation_id(&[493]) {
493 => { /* MUT_CASE 493 */ if false { recover_orphan_pending_dispatches(&shared_for_restart_reports).await; } },
_ => { recover_orphan_pending_dispatches(&shared_for_restart_reports).await; }
};

            // Kick off turns for channels that have queued messages but no
            // active turn. Without this, restored pending queues and handoff
            // injections sit idle until the next user message arrives.
            kickoff_idle_queues(
                &ctx_for_kickoff,
                &shared_for_restart_reports,
                &token_for_kickoff,
                &provider_for_restore,
            )
            .await;

            // codex review round-7 P2 (#1332): now that the
            // gateway has had a chance to settle and live
            // queues have been kicked off, best-effort
            // delete any `📬 메시지 대기 중` Discord cards
            // whose mapping the round-6 filter pruned.
            // Without this loop the cards stay forever (the
            // owning mapping was just removed, so no future
            // dispatch / queue-exit event can reach them).
            // #5035 (A8): the helper re-decides each card through the gate.
            match rb_mutation_id(&[494]) {
494 => { /* MUT_CASE 494 */ delete_stale_queued_placeholder_cards(
                &http_for_tmux,
                &shared_for_tmux2,
                &stale_cards_to_delete,
            )
            ; },
_ => { delete_stale_queued_placeholder_cards(
                &http_for_tmux,
                &shared_for_tmux2,
                &stale_cards_to_delete,
            )
            .await; }
};

            // #122: Reconcile phase complete — open intake
            match rb_mutation_id(&[495]) {
495 => { /* MUT_CASE 495 */ crate::services::discord::runtime_bootstrap::complete_active_reconcile(
                &shared_for_restart_reports,
            )
            ; },
_ => { crate::services::discord::runtime_bootstrap::complete_active_reconcile(
                &shared_for_restart_reports,
            )
            .await; }
};
            let ts = chrono::Local::now().format("%H:%M:%S");
            // #5462 S5 §7.2-4: every provider bot prints this line, so untagged
            // it cannot say WHICH intake opened — and the reconcile-window
            // incidents are diagnosed by lining this moment up against one
            // provider's own destructive log entries.
            tracing::info!(
                provider = %provider_for_restore.as_str(),
                "  [{ts}] ✓ Reconcile complete — intake open"
            );
        } }
}; // end of !is_utility_bot recovery block

        // Kick off again to drain messages queued during reconcile window
        kickoff_idle_queues(
            &ctx_for_kickoff,
            &shared_for_restart_reports,
            &token_for_kickoff,
            &provider_for_restore,
        )
        .await;

        // Thread-map validation is best-effort hygiene and can spend
        // multiple REST round-trips on startup. Do not block intake
        // reopening or queued-turn kickoff on it.
        if (match rb_mutation_id(&[496]) {
496 => { /* MUT_CASE 496 */ !(shared_for_tmux2.pg_pool.is_some()) },
_ => { shared_for_tmux2.pg_pool.is_some() }
})
            && (match rb_mutation_id(&[497]) {
497 => { /* MUT_CASE 497 */ STARTUP_THREAD_MAP_VALIDATION_STARTED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err() },
_ => { STARTUP_THREAD_MAP_VALIDATION_STARTED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok() }
})
        {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::info!("  [{ts}] 🧹 THREAD-MAP: continuing validation in background");
            spawn_startup_thread_map_validation(
                shared_for_tmux2.pg_pool.clone(),
                token_for_kickoff.clone(),
            );
        }

        // §7.2-4: the one arrival that IS a provider reconcile completing.
        match rb_mutation_id(&[498]) {
498 => { /* MUT_CASE 498 */ run_startup_diagnostic_after_reconcile_barrier_for_provider(
            &provider_for_restore,
            startup_reconcile_remaining_for_restore,
            startup_doctor_started_for_restore,
            health_registry_for_startup_doctor,
            api_port,
        )
        ; },
_ => { run_startup_diagnostic_after_reconcile_barrier_for_provider(
            &provider_for_restore,
            startup_reconcile_remaining_for_restore,
            startup_doctor_started_for_restore,
            health_registry_for_startup_doctor,
            api_port,
        )
        .await; }
};

        // NOW flush restart reports (recovery is done, safe to delete them)
        match rb_mutation_id(&[499]) {
499 => { /* MUT_CASE 499 */ flush_restart_reports(
            &http_for_restart_reports,
            &shared_for_restart_reports,
            &provider_for_restore,
        )
        ; },
_ => { flush_restart_reports(
            &http_for_restart_reports,
            &shared_for_restart_reports,
            &provider_for_restore,
        )
        .await; }
};
        // Continue flushing in a loop for any reports created later
        match rb_mutation_id(&[500]) {
500 => { /* MUT_CASE 500 */ loop {
            tokio::time::sleep(RESTART_REPORT_FLUSH_INTERVAL).await;
            flush_restart_reports(
                &http_for_restart_reports,
                &shared_for_restart_reports,
                &provider_for_restore,
            )
            .await; break;
        } },
_ => { loop {
            tokio::time::sleep(RESTART_REPORT_FLUSH_INTERVAL).await;
            flush_restart_reports(
                &http_for_restart_reports,
                &shared_for_restart_reports,
                &provider_for_restore,
            )
            .await;
        } }
};
    });
}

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

use super::*;

pub(super) fn run_bot_spawn_recovery_and_flush_restart_reports(
    ctx: &serenity::Context,
    shared_for_tmux: &Arc<SharedData>,
    token_owned: &str,
    provider_for_setup: &ProviderKind,
    reconcile: &Arc<ReconcileBarrier>,
) {
    let http_for_tmux = ctx.http.clone();
    let shared_for_tmux2 = shared_for_tmux.clone();
    let http_for_restart_reports = ctx.http.clone();
    let ctx_for_kickoff = ctx.clone();
    let token_for_kickoff = token_owned.to_string();
    let shared_for_restart_reports = shared_for_tmux.clone();
    let provider_for_restore = provider_for_setup.clone();
    let reconcile = reconcile.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use crate::services::discord::outbound::o_writer_io::agy::recovery;
            let adopted = recovery::adopt_restarted_turns(&shared_for_tmux2).await;
            recovery::resume_adopted_turns(&http_for_tmux, &shared_for_tmux2, adopted);
            crate::services::discord::turn_finalizer::active_supply::drain_agy_at_boot(
                &shared_for_tmux2,
            );
        }
        let is_utility_bot = shared_for_tmux2.settings.read().await.agent.is_some();
        if is_utility_bot {
            mark_reconcile_complete(&shared_for_tmux2);
        } else {
            let restore = super::queued_recovery::restore_queued_work(
                &http_for_tmux,
                &shared_for_tmux2,
                &provider_for_restore,
            );
            boot_catch_up(
                &http_for_tmux,
                &ctx_for_kickoff.cache,
                &shared_for_tmux2,
                &provider_for_restore,
                register_candidates,
                restore,
            )
            .await;

            purge_legacy_durable_handoffs();

            kickoff_idle_queues(
                &ctx_for_kickoff,
                &shared_for_restart_reports,
                &token_for_kickoff,
                &provider_for_restore,
            )
            .await;

            crate::services::discord::runtime_bootstrap::complete_active_reconcile(
                &shared_for_restart_reports,
            )
            .await;
        }
        #[cfg(unix)]
        crate::services::discord::outbound::o_writer_io::agy::recovery::recover_pending(
            &http_for_tmux,
            &shared_for_tmux2,
            None,
        )
        .await;
        let ts = chrono::Local::now().format("%H:%M:%S");
        if is_utility_bot {
            tracing::info!("  [{ts}] ✓ Utility bot reconcile — skipped catch-up");
        } else {
            tracing::info!(
                provider = %provider_for_restore.as_str(),
                "  [{ts}] ✓ Reconcile complete — intake open"
            );
        }

        kickoff_idle_queues(
            &ctx_for_kickoff,
            &shared_for_restart_reports,
            &token_for_kickoff,
            &provider_for_restore,
        )
        .await;

        reconcile.arrive(Some(&provider_for_restore)).await;

        loop {
            flush_restart_reports(
                &http_for_restart_reports,
                &shared_for_restart_reports,
                &provider_for_restore,
            )
            .await;
            tokio::time::sleep(RESTART_REPORT_FLUSH_INTERVAL).await;
        }
    });
}

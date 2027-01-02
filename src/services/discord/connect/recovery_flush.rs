use super::*;
use crate::services::chat::queue_dispatch::kickoff::kickoff_idle_queues;

pub(super) fn run_bot_spawn_recovery_and_flush_restart_reports(
    ctx: &serenity::Context,
    shared_for_tmux: &Arc<SharedData>,
    provider_for_setup: &ProviderKind,
    reconcile: &Arc<ReconcileBarrier>,
) {
    let http_for_tmux = ctx.http.clone();
    let shared_for_tmux2 = shared_for_tmux.clone();
    let ctx_for_kickoff = ctx.clone();
    let shared_for_restart_reports = shared_for_tmux.clone();
    let provider_for_restore = provider_for_setup.clone();
    let reconcile = reconcile.clone();
    tokio::spawn(async move {
        {
            use crate::services::chat::outbound::answer_port::agy::recovery;
            recovery::adopt_restarted_turns(&shared_for_tmux2, Some(&http_for_tmux)).await;
            #[cfg(unix)]
            crate::services::chat::finish::active_supply::drain_agy_at_boot(&shared_for_tmux2);
        }
        let is_utility_bot = shared_for_tmux2.settings.read().await.agent.is_some();
        if is_utility_bot {
            mark_reconcile_complete(&shared_for_tmux2);
        } else {
            let restore = crate::services::chat::recovery::boot::queued::restore_queued_work(
                &shared_for_tmux2,
                &provider_for_restore,
            );
            boot_catch_up(
                &http_for_tmux,
                crate::inbound::READER,
                &ctx_for_kickoff.cache,
                &shared_for_tmux2,
                &provider_for_restore,
                crate::services::chat::recovery::boot::queued::register_candidates,
                restore,
            )
            .await;

            purge_legacy_durable_handoffs();

            kickoff_idle_queues(&shared_for_restart_reports, &provider_for_restore, false).await;

            crate::services::chat::recovery::boot::queued::complete_active_reconcile(
                &shared_for_restart_reports,
            )
            .await;
        }
        crate::services::chat::outbound::answer_port::agy::recovery::recover_pending(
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

        kickoff_idle_queues(&shared_for_restart_reports, &provider_for_restore, false).await;

        reconcile.arrive(Some(&provider_for_restore)).await;

        loop {
            restart_report::flush_restart_reports(
                &shared_for_restart_reports,
                &provider_for_restore,
            )
            .await;
            tokio::time::sleep(RESTART_REPORT_FLUSH_INTERVAL).await;
        }
    });
}

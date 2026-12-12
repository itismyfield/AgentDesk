use super::*;
use crate::services::discord::outbound::confirmation::send_terminal_notice_http_once;
use crate::services::discord::outbound::restart_report_types::RestartCompletionReport;
use crate::services::discord::scheduled_turn::ScheduledTurnMark;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::restart_notice::{Intent, reserve_direct};

pub(super) fn confirmed_provider(
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
) -> Option<ShadowProvider> {
    if row.runtime_kind_unknown_on_disk || row.routine_presentation.process_thread.is_some() {
        return None;
    }
    shadow_for(provider, row.runtime_kind)
}

fn shadow_for(provider: &ProviderKind, kind: Option<RuntimeHandoffKind>) -> Option<ShadowProvider> {
    match (provider, kind) {
        (ProviderKind::Claude, Some(RuntimeHandoffKind::ClaudeTui)) => Some(ShadowProvider::Claude),
        (ProviderKind::Codex, Some(RuntimeHandoffKind::CodexTui)) => Some(ShadowProvider::Codex),
        _ => None,
    }
}

pub(super) async fn settle_downtime(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    report: &RestartCompletionReport,
) -> bool {
    if row.silent_turn
        || row.headless_process_start
        || super::super::is_synthetic_headless_message_id_raw(row.user_msg_id)
        || matches!(row.scheduled, ScheduledTurnMark::Scheduled { .. })
        || row.provider_kind().as_ref() != Some(provider)
    {
        return false;
    }
    let Some(shadow) = shadow_for(provider, row.own_channel_kind(report.channel_id)) else {
        return false;
    };
    let channel = ChannelId::new(row.channel_id);
    let Ok(owned) = completion_delivery::o_owns_recovery_body(row, row.channel_id) else {
        return true;
    };
    let owner = owned.then_some(provider);
    schedule(http, shared, row, channel, shadow, "", owner).await;
    let reason = "recovery_interrupted_during_downtime";
    finish_recovered_turn_mailbox(shared, provider, channel, reason).await;
    if let inflight::ReconcileClearOutcome::Delegated(inflight::GuardedClearOutcome::Cleared) =
        inflight::clear_inflight_state_for_reconcile(provider, row)
    {
        (shared.runtime_ports.clear_loaded_restart_report)(Some(report));
        super::super::queue_io::input_owner::closed::closed(shared, provider, channel, reason);
    }
    true
}

pub(super) async fn schedule(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    row: &inflight::InflightTurnState,
    channel: ChannelId,
    provider: ShadowProvider,
    text: &str,
    _o_owner: Option<&ProviderKind>,
) {
    #[cfg(unix)]
    if let Some(owner) = _o_owner {
        super::super::outbound::completed_turn_ledger::o_pending::capture(owner, row).await;
    }
    let nonce = row.turn_nonce.as_deref();
    let (Some(root), Some(intent)) = (
        crate::config::runtime_root(),
        Intent::exact(channel.get(), provider, nonce, row.born_generation),
    ) else {
        return;
    };
    match tokio::task::spawn_blocking(move || reserve_direct(&root, &intent)).await {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return,
        error => return tracing::warn!(%channel, ?error, "restart notice reservation failed"),
    }
    let marker = if text == completion_delivery::RECOVERY_NEUTRAL_NOTICE {
        text.to_owned()
    } else {
        interrupted_recovery_message(row, "")
    };
    let (http, shared) = (http.clone(), shared.clone());
    super::super::task_supervisor::spawn_observed("restart_recovery_notice", async move {
        if let Err(error) = send_terminal_notice_http_once(&http, &shared, channel, &marker).await {
            tracing::warn!(%channel, %error, "restart notice delivery unconfirmed");
        }
    });
}

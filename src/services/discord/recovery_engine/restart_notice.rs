use super::*;
use crate::services::discord::outbound::confirmation::send_terminal_notice_http_once;
use crate::services::tui_o::shadow::ShadowProvider;
use crate::services::tui_o::store::restart_notice::{Intent, reserve_direct};

pub(super) fn confirmed_provider(
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
) -> Option<ShadowProvider> {
    if row.runtime_kind_unknown_on_disk || row.routine_presentation.process_thread.is_some() {
        return None;
    }
    match (provider, row.runtime_kind) {
        (ProviderKind::Claude, Some(RuntimeHandoffKind::ClaudeTui)) => Some(ShadowProvider::Claude),
        (ProviderKind::Codex, Some(RuntimeHandoffKind::CodexTui)) => Some(ShadowProvider::Codex),
        _ => None,
    }
}

pub(super) async fn schedule(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    row: &inflight::InflightTurnState,
    channel: ChannelId,
    provider: ShadowProvider,
    text: &str,
) {
    let intent = Intent::exact(
        channel.get(),
        provider,
        row.turn_nonce.as_deref(),
        row.born_generation,
    );
    if !matches!(reserve(intent).await, Ok(true)) {
        return;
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

pub(super) async fn reserve(intent: Option<Intent>) -> Result<bool, ()> {
    let Some(intent) = intent else {
        return Ok(false);
    };
    let root = crate::config::runtime_root().ok_or(())?;
    let channel = intent.channel;
    match tokio::task::spawn_blocking(move || reserve_direct(&root, &intent)).await {
        Ok(Ok(reserved)) => Ok(reserved),
        error => {
            tracing::warn!(%channel, ?error, "restart notice reservation failed");
            Err(())
        }
    }
}

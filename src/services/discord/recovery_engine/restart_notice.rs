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
    shadow_for(provider, row.runtime_kind)
}

fn shadow_for(provider: &ProviderKind, kind: Option<RuntimeHandoffKind>) -> Option<ShadowProvider> {
    match (provider, kind) {
        (ProviderKind::Claude, Some(RuntimeHandoffKind::ClaudeTui)) => Some(ShadowProvider::Claude),
        (ProviderKind::Codex, Some(RuntimeHandoffKind::CodexTui)) => Some(ShadowProvider::Codex),
        _ => None,
    }
}

pub(super) fn downtime_provider(
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
) -> Option<ShadowProvider> {
    if row.silent_turn
        || row.headless_process_start
        || super::super::is_synthetic_headless_message_id_raw(row.user_msg_id)
        || row.provider_kind().as_ref() != Some(provider)
    {
        return None;
    }
    shadow_for(provider, row.own_channel_kind(row.channel_id))
}

impl inflight::InflightTurnState {
    pub(in crate::services::discord) fn downtime_attempt_before(&self, current: u64) -> bool {
        self.drain_before(current)
            && self.born_generation != 0
            && Some(self.born_generation) <= self.restart_generation
            && self
                .turn_nonce
                .as_deref()
                .is_some_and(|n| !n.trim().is_empty())
            && self
                .restart_attempt
                .as_deref()
                .is_some_and(|a| !a.is_empty())
    }

    pub(in crate::services::discord) fn resumable_downtime(&self, current: u64) -> bool {
        self.downtime_attempt_before(current)
            && self
                .provider_kind()
                .and_then(|p| downtime_provider(&p, self))
                .is_some()
    }
}

pub(super) async fn interrupt(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    row: &inflight::InflightTurnState,
    channel: ChannelId,
    shadow: ShadowProvider,
    text: &str,
    owner: Option<&ProviderKind>,
) -> RecoveryRelayOutcome {
    let reserved = row.terminal_delivery_completed()
        || schedule(http, shared, row, channel, shadow, text).await;
    let captured = capture(row, owner).await;
    if reserved && captured {
        RecoveryRelayOutcome::NoticeOnly
    } else {
        RecoveryRelayOutcome::SettlementPending
    }
}

pub(super) async fn capture(
    row: &inflight::InflightTurnState,
    owner: Option<&ProviderKind>,
) -> bool {
    match owner {
        None => true,
        #[cfg(unix)]
        Some(provider) => {
            super::super::outbound::completed_turn_ledger::o_pending::capture(provider, row).await
        }
        #[cfg(not(unix))]
        Some(_) => {
            let _ = row;
            false
        }
    }
}

async fn schedule(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    row: &inflight::InflightTurnState,
    channel: ChannelId,
    provider: ShadowProvider,
    text: &str,
) -> bool {
    let Some(intent) = Intent::exact(
        channel.get(),
        provider,
        row.turn_nonce.as_deref(),
        row.born_generation,
    ) else {
        return false;
    };
    match reserve(intent).await {
        Ok(true) => {}
        Ok(false) => return true,
        Err(()) => return false,
    }
    let marker = if text == completion_delivery::RECOVERY_NEUTRAL_NOTICE {
        text.to_owned()
    } else {
        stale_inflight_message("")
    };
    tracing::info!(
        channel_id = channel.get(), ?provider, turn_nonce = row.turn_nonce.as_deref(),
        ?row.restart_mode, "recovery reserved an undelivered-response notice"
    );
    let (http, shared) = (http.clone(), shared.clone());
    super::super::task_supervisor::spawn_observed("restart_recovery_notice", async move {
        if let Err(error) = send_terminal_notice_http_once(&http, &shared, channel, &marker).await {
            tracing::warn!(%channel, %error, "restart notice delivery unconfirmed");
        }
    });
    true
}

pub(super) fn drains_agy(row: &inflight::InflightTurnState) -> bool {
    !row.agy_recorded_output && row.agy_drain()
}

pub(super) async fn settle_agy(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    row: &inflight::InflightTurnState,
    channel: ChannelId,
    turn: &str,
) -> bool {
    use crate::db::turns::TerminalOutcome;
    let current = shared.restart.current_generation;
    if !drains_agy(row)
        || !row.restart_generation.is_some_and(|g| g > 0 && g < current)
        || row.born_generation >= current
    {
        return false;
    }
    let provider = &ProviderKind::Antigravity;
    let interrupted = !row.terminal_delivery_completed();
    let failed = TerminalOutcome::Failed;
    if interrupted {
        let recorded =
            super::receipt_settle::record(shared.pg_pool.as_ref(), row, failed, chrono::Utc::now())
                .await;
        if !recorded || !schedule(http, shared, row, channel, ShadowProvider::Antigravity, "").await
        {
            return false;
        }
    }
    if row.clear_restarted_pathless_row(provider, current, false)
        != inflight::GuardedClearOutcome::Cleared
    {
        return false;
    }
    if interrupted {
        crate::services::observability::emit_turn_finished_with_dispatch_kind(
            provider.as_str(),
            row.channel_id,
            row.dispatch_id.as_deref(),
            row.session_key.as_deref(),
            Some(turn),
            failed.as_str(),
            recovered_turn_duration_ms(Some(&row.started_at)).unwrap_or_default(),
            false,
            None,
        );
    }
    super::super::queue_io::input_owner::closed::closed(
        shared,
        provider,
        channel,
        "agy_drain_restart",
    );
    true
}

pub(super) async fn reserve(intent: Intent) -> Result<bool, ()> {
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

#[test]
fn recorded_acp_never_uses_pathless_restart_drain() {
    let mut row = inflight::InflightTurnState::new(
        ProviderKind::Antigravity,
        1,
        None,
        2,
        1_479_833_900_000_000_001,
        3,
        "prompt".into(),
        None,
        None,
        None,
        None,
        0,
    );
    row.headless_process_start = true;
    row.restart_mode = Some(crate::domain::lifecycle::InflightRestartMode::DrainRestart);
    assert!(drains_agy(&row));
    row.agy_recorded_output = true;
    assert!(!drains_agy(&row));
}

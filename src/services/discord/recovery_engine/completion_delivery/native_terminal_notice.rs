use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::agent_protocol::NativeTerminalKind;
use crate::services::agent_recovery::detector::has_account_quota_marker;
use crate::services::discord::outbound::serenity_reference::{
    send_referenced_lifecycle_notice, send_unreferenced_lifecycle_notice,
};
use crate::services::discord::turn_bridge::stream_loop::codex_error_guidance;

pub(in crate::services::discord) struct NativeTerminalNotice(
    pub(in crate::services::discord) String,
);

impl inflight::InflightTurnState {
    pub(in crate::services::discord) fn native_terminal_notice(
        &self,
    ) -> Option<NativeTerminalNotice> {
        let error = self.tui_terminal_error.as_ref()?;
        if self.provider != ProviderKind::Codex.as_str()
            || self.runtime_kind != Some(RuntimeHandoffKind::CodexTui)
            || self.tui_terminal_kind != Some(NativeTerminalKind::Completed)
            || self.turn_nonce.as_deref().is_none_or(str::is_empty)
        {
            return None;
        }
        let code = if error.code == "usage_limit_exceeded" {
            "usage limit exceeded"
        } else {
            &error.code
        };
        let combined = format!("{} {code}", error.message).to_lowercase();
        if !has_account_quota_marker(&combined) {
            return None;
        }
        codex_error_guidance(&error.message, code).map(NativeTerminalNotice)
    }

    pub(in crate::services::discord) fn failed_notice_ack(&self) -> bool {
        self.terminal_receipt
            .is_some_and(|stamp| stamp.outcome == TerminalOutcome::Failed)
    }
}

impl NativeTerminalNotice {
    pub(super) async fn send(
        &self,
        http: &Arc<serenity::Http>,
        shared: &Arc<SharedData>,
        row: &inflight::InflightTurnState,
    ) -> CapturedRecoveryDelivery {
        let event = "codex_terminal_quota";
        let channel = ChannelId::new(row.channel_id);
        let correlation = format!(
            "{event}:{}:{}:{}",
            row.provider,
            row.channel_id,
            row.turn_nonce.as_deref().unwrap_or_default()
        );
        let request = async {
            if let Some(user) = inflight::opt_message_id(row.user_msg_id).filter(|id| {
                !crate::services::discord::is_synthetic_headless_message_id_raw(id.get())
            }) {
                send_referenced_lifecycle_notice(
                    http.clone(),
                    shared.clone(),
                    channel,
                    user,
                    &self.0,
                    correlation,
                    event.into(),
                )
                .await
            } else {
                send_unreferenced_lifecycle_notice(
                    http.clone(),
                    shared.clone(),
                    channel,
                    &self.0,
                    correlation,
                    event.into(),
                )
                .await
            }
        };
        let sent = BodySource::from_state(row)
            .observe(BodySite::RecoveryNotice, BodyOffer::NonBody, request)
            .await;
        let outcome = match sent {
            Ok(Some(_)) => RecoveryRelayOutcome::Delivered,
            Ok(None) => RecoveryRelayOutcome::NoticeOnly,
            Err(_) => RecoveryRelayOutcome::TransientFailure,
        };
        CapturedRecoveryDelivery::without_anchor(outcome, true)
    }

    pub(in crate::services::discord) async fn deliver(
        &self,
        http: Option<&Arc<serenity::Http>>,
        shared: &Arc<SharedData>,
        row: &mut inflight::InflightTurnState,
        actor: Option<Arc<CancelToken>>,
    ) -> bool {
        let Some(current) =
            inflight::load_inflight_state_read_only(&ProviderKind::Codex, row.channel_id)
        else {
            return false;
        };
        if !inflight::InflightEpisodePin::from_state(row).matches_state(&current)
            || current.save_generation != row.save_generation
            || current.tui_terminal_error != row.tui_terminal_error
            || current.tui_terminal_kind != row.tui_terminal_kind
            || current.restart_mode.is_some()
            || current.rebind_origin
        {
            return false;
        }
        *row = current;
        if row.terminal_receipt.is_some() {
            return row.failed_notice_ack();
        }
        let Some(http) = http else { return false };
        let delivery = self.send(http, shared, row).await;
        let payload = CapturedReadyDeliveryCommit {
            shared: shared.clone(),
            state: row.clone(),
            actor,
            quiet_restart_generation: None,
            delivery,
        };
        let mailbox = shared.mailbox(ChannelId::new(row.channel_id));
        let Some(committed) = commit_captured_ready_delivery(&mailbox, payload).await else {
            return false;
        };
        *row = committed.state;
        row.failed_notice_ack()
    }
}

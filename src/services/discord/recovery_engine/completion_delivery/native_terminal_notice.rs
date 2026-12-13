use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::agent_protocol::NativeTerminalKind;
use crate::services::agent_recovery::detector::has_account_quota_marker;
use crate::services::discord::outbound::serenity_reference::{
    send_referenced_lifecycle_notice, send_unreferenced_lifecycle_notice,
};
use crate::services::discord::turn_bridge::stream_loop::codex_error_guidance;

const EVENT: &str = "codex_terminal_quota";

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

    fn quota_correlation(&self) -> String {
        format!(
            "{EVENT}:{}:{}:{}",
            self.provider,
            self.channel_id,
            self.turn_nonce.as_deref().unwrap_or_default()
        )
    }

    fn quota_ack(
        &self,
        message_id: std::num::NonZeroU64,
    ) -> Option<inflight::model::CodexQuotaAck> {
        let key = crate::services::discord::outbound::outbound_fingerprint(&[
            &self.quota_correlation(),
            &self.user_msg_id.to_string(),
        ]);
        Some(inflight::model::CodexQuotaAck {
            message_id,
            event_key: u64::from_str_radix(&key, 16).ok()?,
        })
    }

    pub(in crate::services::discord) fn failed_notice_ack(&self) -> bool {
        self.terminal_receipt
            .filter(|stamp| stamp.outcome == TerminalOutcome::Failed)
            .and_then(|stamp| stamp.codex_quota_ack)
            .is_some_and(|ack| self.quota_ack(ack.message_id) == Some(ack))
    }

    pub(in crate::services::discord) fn owes_quota_notice(&self) -> bool {
        self.native_terminal_notice().is_some() && !self.failed_notice_ack()
    }
}

impl NativeTerminalNotice {
    pub(super) async fn send(
        &self,
        http: &Arc<serenity::Http>,
        shared: &Arc<SharedData>,
        row: &inflight::InflightTurnState,
    ) -> CapturedRecoveryDelivery {
        let channel = ChannelId::new(row.channel_id);
        let correlation = row.quota_correlation();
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
                    EVENT.into(),
                )
                .await
            } else {
                send_unreferenced_lifecycle_notice(
                    http.clone(),
                    shared.clone(),
                    channel,
                    &self.0,
                    correlation,
                    EVENT.into(),
                )
                .await
            }
        };
        let sent = BodySource::from_state(row)
            .observe(BodySite::RecoveryNotice, BodyOffer::NonBody, request)
            .await;
        let outcome = match sent {
            Ok(Some(id)) => {
                let mut delivery =
                    CapturedRecoveryDelivery::without_anchor(RecoveryRelayOutcome::Delivered, true);
                delivery.codex_quota_ack =
                    std::num::NonZeroU64::new(id.get()).and_then(|id| row.quota_ack(id));
                return delivery;
            }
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
        if row.failed_notice_ack() {
            return true;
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

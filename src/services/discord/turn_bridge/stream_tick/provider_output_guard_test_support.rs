use super::*;
use crate::services::discord::formatting::ReplaceLongMessageOutcome;
use crate::services::discord::gateway::GatewayFuture;
use crate::services::tui_o::channel_policy::SinkOp;
use std::sync::Mutex;

#[derive(Default)]
pub struct CapturingGateway {
    pub sends: Mutex<Vec<String>>,
    pub edits: Mutex<Vec<String>>,
    pub deletes: Mutex<Vec<u64>>,
    /// Id a send returns; 0 keeps the default 2.
    pub send_id: u64,
    /// Whether the gateway delivers directly, as a live Discord gateway does.
    pub direct: bool,
    /// A message id whose first delete fails with a server error; 0 for none.
    pub fail_delete_once: std::sync::atomic::AtomicU64,
    /// When set, every send or edit is checked against the watched adoption as it is made.
    pub check: Option<crate::services::tui_o::channel_policy::BodyCheck>,
    /// When set, every edit first clears this provider/channel's inflight row.
    pub clear_row_on_edit: Option<(ProviderKind, u64)>,
}

impl CapturingGateway {
    fn observe(&self, channel: ChannelId, op: SinkOp, content: &str) {
        if let Some(check) = &self.check {
            check.sink(channel.get(), op, content);
        }
    }
}

impl TurnGateway for CapturingGateway {
    fn send_message<'a>(
        &'a self,
        channel_id: ChannelId,
        _content: &'a str,
        _: bool,
    ) -> GatewayFuture<'a, Result<MessageId, String>> {
        self.observe(channel_id, SinkOp::Post, _content);
        self.sends
            .lock()
            .expect("sends lock")
            .push(_content.to_string());
        let id = if self.send_id == 0 { 2 } else { self.send_id };
        Box::pin(async move { Ok(MessageId::new(id)) })
    }

    fn edit_message<'a>(
        &'a self,
        channel_id: ChannelId,
        _message_id: MessageId,
        content: &'a str,
        _: bool,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.observe(channel_id, SinkOp::Patch, content);
        if let Some((provider, channel)) = &self.clear_row_on_edit {
            crate::services::discord::inflight::clear_inflight_state(provider, *channel);
        }
        self.edits
            .lock()
            .expect("edits lock")
            .push(content.to_string());
        Box::pin(async { Ok(()) })
    }

    fn replace_message_with_outcome<'a>(
        &'a self,
        channel_id: ChannelId,
        _message_id: MessageId,
        _content: &'a str,
    ) -> GatewayFuture<'a, Result<ReplaceLongMessageOutcome, String>> {
        self.observe(channel_id, SinkOp::Patch, _content);
        Box::pin(async { Ok(ReplaceLongMessageOutcome::EditedOriginal) })
    }

    fn delete_message<'a>(
        &'a self,
        _channel_id: ChannelId,
        message_id: MessageId,
    ) -> GatewayFuture<'a, Result<(), String>> {
        self.deletes
            .lock()
            .expect("deletes lock")
            .push(message_id.get());
        let failing = std::sync::atomic::Ordering::SeqCst;
        let fail = self
            .fail_delete_once
            .compare_exchange(message_id.get(), 0, failing, failing)
            .is_ok();
        Box::pin(async move {
            match fail {
                true => Err("HTTP 500 Internal Server Error".to_string()),
                false => Ok(()),
            }
        })
    }

    fn schedule_retry_with_history<'a>(
        &'a self,
        _channel_id: ChannelId,
        _user_message_id: MessageId,
        _user_text: &'a str,
    ) -> GatewayFuture<'a, ()> {
        Box::pin(async {})
    }

    fn dispatch_queued_turn<'a>(
        &'a self,
        _channel_id: ChannelId,
        _intervention: &'a Intervention,
        _request_owner_name: &'a str,
        _has_more_queued_turns: bool,
        _dispatch_lease: Option<std::sync::Arc<crate::services::turn_orchestrator::DispatchLease>>,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn validate_live_routing<'a>(
        &'a self,
        _channel_id: ChannelId,
    ) -> GatewayFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn requester_mention(&self) -> Option<String> {
        None
    }

    fn can_chain_locally(&self) -> bool {
        false
    }

    fn can_deliver_directly(&self) -> bool {
        self.direct
    }

    fn bot_owner_provider(&self) -> Option<ProviderKind> {
        Some(ProviderKind::Claude)
    }
}

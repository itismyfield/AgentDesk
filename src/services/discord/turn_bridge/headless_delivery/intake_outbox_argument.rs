use super::*;

use crate::services::discord::outbound::body_census::BodySource;
use crate::services::discord::outbound::notification_policy::{
    HEADLESS_DELIVERY_REASON, SCHEDULED_ROUTINE_DELIVERY_REASON,
};

struct IntakeOutboxArgument(Option<i64>);

impl IntakeOutboxArgument {
    fn from_inflight(state: &InflightTurnState) -> Self {
        Self(state.intake_outbox_id())
    }
}

pub struct HeadlessDeliveryArguments<'a> {
    shared: &'a Arc<SharedData>,
    channel_id: ChannelId,
    // `None` for a recovery turn with no anchored user message (user_msg_id == 0).
    owning_user_msg_id: Option<MessageId>,
    session_key: Option<&'a str>,
    delivery_bot: Option<&'a str>,
    _intake_outbox_id: IntakeOutboxArgument,
    body_source: BodySource,
    provider: &'a ProviderKind,
    born_generation: u64,
    producer_turn_nonce: Option<&'a str>,
    process_thread: bool,
    delivery_reason: &'static str,
    content: &'a str,
    cancel_token: Option<&'a CancelToken>,
}

pub struct HeadlessDeliveryInputs<'a> {
    pub shared: &'a Arc<SharedData>,
    pub channel_id: ChannelId,
    pub owning_user_msg_id: Option<MessageId>,
    pub session_key: Option<&'a str>,
    pub provider: &'a ProviderKind,
    pub content: &'a str,
    pub cancel_token: Option<&'a CancelToken>,
}

#[derive(Clone)]
pub(super) struct HeadlessDeliveryRuntimeArguments<'a> {
    pub(super) shared: &'a Arc<SharedData>,
    pub(super) channel_id: ChannelId,
    pub(super) owning_user_msg_id: Option<MessageId>,
    pub(super) session_key: Option<&'a str>,
    pub(super) delivery_bot: Option<&'a str>,
    pub(super) provider: &'a ProviderKind,
    pub(super) born_generation: u64,
    pub(super) producer_turn_nonce: Option<&'a str>,
    pub(super) process_thread: bool,
    pub(super) delivery_reason: &'static str,
    pub(super) intake_outbox_id: Option<i64>,
    pub(super) body_source: BodySource,
    pub(super) content: &'a str,
    pub(super) cancel_token: Option<&'a CancelToken>,
}

impl<'a> HeadlessDeliveryArguments<'a> {
    pub(super) fn body_source(&self) -> BodySource {
        self.body_source.clone()
    }
    pub(super) fn into_runtime_arguments(self) -> HeadlessDeliveryRuntimeArguments<'a> {
        let IntakeOutboxArgument(intake_outbox_id) = self._intake_outbox_id;
        HeadlessDeliveryRuntimeArguments {
            shared: self.shared,
            channel_id: self.channel_id,
            owning_user_msg_id: self.owning_user_msg_id,
            session_key: self.session_key,
            delivery_bot: self.delivery_bot,
            provider: self.provider,
            born_generation: self.born_generation,
            producer_turn_nonce: self.producer_turn_nonce,
            process_thread: self.process_thread,
            delivery_reason: self.delivery_reason,
            intake_outbox_id,
            body_source: self.body_source,
            content: self.content,
            cancel_token: self.cancel_token,
        }
    }
}

pub fn assemble_headless_delivery_arguments<'a>(
    inflight_state: &'a InflightTurnState,
    inputs: HeadlessDeliveryInputs<'a>,
) -> HeadlessDeliveryArguments<'a> {
    HeadlessDeliveryArguments {
        shared: inputs.shared,
        channel_id: inputs.channel_id,
        owning_user_msg_id: inputs.owning_user_msg_id,
        session_key: inputs.session_key,
        delivery_bot: inflight_state.delivery_bot.as_deref(),
        _intake_outbox_id: IntakeOutboxArgument::from_inflight(inflight_state),
        body_source: BodySource::from_state(inflight_state),
        provider: inputs.provider,
        born_generation: inflight_state.born_generation,
        // The turn's own nonce, copied from its cancel token at intake; empty means unknown.
        producer_turn_nonce: inflight_state
            .turn_nonce
            .as_deref()
            .filter(|nonce| !nonce.is_empty()),
        process_thread: inflight_state.routine_presentation.process_thread.is_some(),
        delivery_reason: if inflight_state.routine_presentation.scheduled_start() {
            SCHEDULED_ROUTINE_DELIVERY_REASON
        } else {
            HEADLESS_DELIVERY_REASON
        },
        content: inputs.content,
        cancel_token: inputs.cancel_token,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::provider::ProviderKind;

    #[test]
    fn delivery_argument_carries_inflight_intake_outbox_identity() {
        let mut state = InflightTurnState::new(
            ProviderKind::Claude,
            42,
            Some("adk-cdx".to_string()),
            7,
            8,
            9,
            "hello".to_string(),
            None,
            Some("AgentDesk-claude-adk-cdx".to_string()),
            Some("/tmp/out.jsonl".to_string()),
            None,
            0,
        );
        state.adopt_intake_outbox(Some(5071));

        assert_eq!(IntakeOutboxArgument::from_inflight(&state).0, Some(5071));
    }
}

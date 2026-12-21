//! Durable-intent state transitions. Runtime side effects live in the watchdog.

use super::*;

impl RecoveryRuntime {
    pub(super) fn binding_for_channel(&self, channel: &str) -> Option<ChannelRecoveryBinding> {
        if let Some(state) = self.states.get(channel).filter(|state| state.lock_held()) {
            return state.context.as_ref()?.binding(state);
        }
        self.catalog.channels.get(channel).cloned()
    }

    pub(super) fn writer_provider(
        &self,
        state: &ChannelState,
        agent: &str,
    ) -> Option<ProviderKind> {
        state
            .context
            .as_ref()
            .and_then(|context| context.provider(state, agent))
    }

    pub(super) fn retry_interrupted_launch(
        &mut self,
        channel: &str,
    ) -> Result<Option<()>, RecoveryStoreError> {
        let Some(state) = self.states.get(channel) else {
            return Ok(None);
        };
        let next = match state.status {
            ChannelRecoveryStatus::FallbackRunning | ChannelRecoveryStatus::TakeoverPending => {
                ChannelRecoveryStatus::TakeoverPending
            }
            ChannelRecoveryStatus::RestorePending => ChannelRecoveryStatus::RestorePending,
            _ => return Ok(None),
        };
        let writer = state.active_writer_agent_id.clone();
        self.append_event(
            channel,
            &writer,
            CheckpointEventKind::Stall,
            CheckpointPayload::compact(
                &writer,
                "",
                "interrupted launch; reconcile before retry",
                "",
                Vec::new(),
                "reconcile runtime",
                "",
            ),
        )
        .map_err(|error| RecoveryStoreError::Conflict(error.message()))?;
        let state = self.states.get_mut(channel).expect("state checked above");
        state.status = next;
        state.generation += 1;
        Ok(Some(()))
    }
}

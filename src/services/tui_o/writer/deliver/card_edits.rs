use super::*;
use crate::services::tui_o::store::ledger::{
    exclusion_reason::{OUTPUT_EXPIRED, STALE_BACKLOG},
    tool_cards::CardEntry,
};

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    pub(in crate::services::tui_o::writer) async fn edit_card(
        &mut self,
        key: &crate::services::tui_o::shadow::UnitKey,
        edit: &super::super::tool_cards::edits::Edit,
    ) -> bool {
        if matches!(
            self.store.ledger().excluded(key),
            Some(STALE_BACKLOG | OUTPUT_EXPIRED)
        ) {
            return true;
        }
        if self.is_stopped() || self.stopping() || !self.delivery_allowed(true) {
            return false;
        }
        let ledger = self.store.ledger();
        let Some((serial, id)) = ledger.tool_card_message(key) else {
            return false;
        };
        let Some(_held) = self.lease.try_acquire(self.channel, serial) else {
            return false;
        };
        let (content, original) = edit.contents();
        let origin = ledger.output_origin(serial).cloned();
        let request = self
            .port
            .edit_tool_card(self.channel, id, content.clone(), original, origin);
        tokio::pin!(request);
        let outcome =
            match poll_fn(|cx| Poll::Ready(self.gate.admit(|_| request.as_mut().poll(cx)))).await {
                Some(Poll::Ready(outcome)) => outcome,
                Some(Poll::Pending) => match tokio::time::timeout(POST_TIMEOUT, request).await {
                    Ok(outcome) => outcome,
                    Err(error) => PostOutcome::Uncertain(error.to_string()),
                },
                None => return false,
            };
        match outcome {
            PostOutcome::Created(message)
                if message.id == id
                    && message.author_id == self.port.bot_id()
                    && message.content == content =>
            {
                tracing::info!(
                    channel = self.channel,
                    msg_id = id,
                    "[tui_o] tool card edited"
                );
            }
            PostOutcome::Refused(404) => {
                tracing::info!(
                    channel = self.channel,
                    msg_id = id,
                    "[tui_o] tool card removed"
                );
            }
            _ => {
                tracing::warn!(
                    channel = self.channel,
                    msg_id = id,
                    "[tui_o] tool card edit pending"
                );
                return false;
            }
        }
        self.record(
            CardEntry::Edited {
                key: key.clone(),
                statuses: edit.statuses(),
            }
            .into(),
        )
        .is_ok()
    }
}

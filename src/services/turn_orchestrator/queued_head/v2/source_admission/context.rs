use super::*;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

impl ChannelMailboxHandle {
    pub async fn v2_exact_turn(
        &self,
        original: PendingQueueItem,
        ticket: String,
    ) -> Result<TurnBind, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            owner.exact_turn(&ticket, &original)
        })
        .await
    }

    pub async fn v2_admission_context(
        &self,
        original: PendingQueueItem,
        ticket: String,
    ) -> Result<Option<serde_json::Value>, String> {
        let ticket = Ticket::new(&ticket)?;
        self.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            owner.exact_turn(&ticket, &original)?;
            let receipt = ticket.receipt(&original);
            Ok(Owner::context_in(&owner.snapshot, &receipt).and_then(|c| c.execution.clone()))
        })
        .await
    }

    pub async fn v2_admit_ticket_with_context(
        &self,
        original: PendingQueueItem,
        ticket: String,
        context: serde_json::Value,
    ) -> Result<Admitted, AdmitError> {
        let ticket = Ticket::new(&ticket).map_err(AdmitError::NotCommitted)?;
        if original.queued_generation == 0 {
            return Err(AdmitError::NotCommitted(
                "the original's queued generation is unsettled".into(),
            ));
        }
        self.own_turn(move |state| {
            let mut context = context;
            if context["metadata"]["imessage_channel"].is_object() {
                context["metadata"]["imessage_channel"]["busy"] = (state.cancel_token.is_some()
                    || context["metadata"]["imessage_channel"]["busy"] == true)
                    .into();
            }
            Ok(match state.queued_head.v2.as_mut() {
                Some(owner) => owner.admit_with_context(&original, ticket, context),
                None => Err(AdmitError::NotCommitted("V2 not adopted".into())),
            })
        })
        .await
        .map_err(|_| AdmitError::Pending)?
    }
}

use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub namespace: String,
    pub ticket: Ticket,
    pub disposition: Disposition,
    pub row: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_bound_notice: Option<uuid::Uuid>,
}

impl Intent {
    pub fn owns_row(&self, row: &Value) -> bool {
        let Some(source) = &self.ticket.source else {
            return false;
        };
        let Some(episode) = &self.ticket.owning_episode else {
            return false;
        };
        row["provider"] == "claude"
            && row["channel_id"] == self.ticket.channel_id
            && row["user_msg_id"] == episode.user_message_id
            && row["born_generation"] == episode.generation
            && row["turn_nonce"] == episode.turn_nonce
            && row["session_id"] == source.session_id
            && row["output_path"].as_str() == source.transcript.to_str()
            && source
                .execution()
                .is_some_and(|execution| execution.matches_row(row))
    }

    pub fn validates(&self, namespace: &str, ticket: &Ticket, outcome: &Outcome) -> bool {
        self.namespace == namespace
            && self.ticket == *ticket
            && ticket.source.as_ref().is_some_and(|source| {
                source.provider == "claude"
                    && !source.session_id.is_empty()
                    && source.file != [0, 0]
                    && source.target == ticket.key["attempt"]["target"]
            })
            && ticket.owning_episode.is_some()
            && self.row.as_ref().is_none_or(|row| self.owns_row(row))
            && ticket.source.is_some()
            && matches!(
                self.disposition,
                Disposition::Cancelled | Disposition::OperatorReleased
            )
            && (self.hold_bound_notice.is_none()
                || self.disposition == Disposition::OperatorReleased)
            && outcome.disposition == self.disposition
            && outcome.range.is_none()
            && outcome.extra.get("control_proof") == serde_json::to_value(self).ok().as_ref()
    }
}

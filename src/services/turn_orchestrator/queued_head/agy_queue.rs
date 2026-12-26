use super::*;
use crate::services::tui_o::store::agy_delivery::QueueEvidence;

pub struct Check {
    persistence: QueuePersistenceContext,
    reply: oneshot::Sender<Result<QueueEvidence, String>>,
}

impl Check {
    pub(super) fn refuse(self, error: String) {
        let _ = self.reply.send(Err(error));
    }

    pub(super) fn run(self, state: &ChannelMailboxState, channel: ChannelId) {
        let _ = self
            .reply
            .send(judge_head(state, &self.persistence, channel));
    }
}

impl ChannelMailboxHandle {
    pub async fn agy_queue_evidence(
        &self,
        persistence: QueuePersistenceContext,
    ) -> Result<QueueEvidence, String> {
        self.request(|reply| {
            ChannelMailboxMsg::Injection(HeadMsg::AgyQueue(Check { persistence, reply }))
        })
        .await
        .map_err(|_| "agy queue mailbox unreachable".to_string())?
    }
}

fn judge_head(
    state: &ChannelMailboxState,
    persistence: &QueuePersistenceContext,
    channel: ChannelId,
) -> Result<QueueEvidence, String> {
    let (provider, token) = (&persistence.provider, &persistence.token_hash);
    if token.is_empty()
        || state
            .last_persistence
            .as_ref()
            .is_some_and(|actor| actor.provider != *provider || actor.token_hash != *token)
    {
        return Err("agy queue is outside its actor namespace".into());
    }
    let (path, namespace) = super::v2::actor::v2_queue(persistence, channel)?;
    super::super::pending_queue_persistence::refuse_dispatch_marker(&path)?;
    let Some(owner) = state.queued_head.v2.as_ref() else {
        if super::compat::read(&path)?.is_none() {
            return Ok(QueueEvidence::CheckedEmpty);
        }
        return Err("agy queue owner is not installed".into());
    };
    let written = match std::fs::read_to_string(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    if !owner.confirms_snapshot(&path, &namespace, written.as_deref()) {
        return Err("agy queue still awaits a durable head verdict".into());
    }
    Ok(if owner.snapshot.items.is_empty() {
        QueueEvidence::CheckedEmpty
    } else {
        QueueEvidence::DurableHandoff
    })
}

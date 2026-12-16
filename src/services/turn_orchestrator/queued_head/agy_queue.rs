use super::super::pending_queue_persistence::{
    load_channel_pending_dispatch_marker_checked, load_channel_pending_queue_checked,
};
use super::super::{clear_fence, injected_inputs::InjectionMsg, remint_fence};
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
            ChannelMailboxMsg::Injection(InjectionMsg::Head(HeadMsg::AgyQueue(Check {
                persistence,
                reply,
            })))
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
        || state.queued_head.v2.is_some()
    {
        return Err("agy queue is outside the legacy actor namespace".into());
    }
    let (queued, _) = load_channel_pending_queue_checked(provider, token, channel)?;
    let marker = load_channel_pending_dispatch_marker_checked(provider, token, channel)?;
    let heads = [state.intervention_queue.first(), queued.first()];
    let injecting = state
        .injection_reserved
        .as_ref()
        .is_some_and(|(_, lease)| Arc::strong_count(lease) > 1);
    match (state.pending_user_dispatch, marker, heads) {
        (None, None, [None, None]) if !injecting => Ok(QueueEvidence::CheckedEmpty),
        (None, None, [Some(live), Some(saved)])
            if !injecting
                && !holds_front(state)
                && state
                    .remint_fence
                    .trusts_queue(&remint_fence::namespace(persistence))
                && !clear_fence::refuses(state, saved)
                && QueueIdentity::of(live) == QueueIdentity::of(saved)
                && same_queue_payload(
                    canonical_item(live, channel),
                    canonical_item(saved, channel),
                ) =>
        {
            Ok(QueueEvidence::DurableHandoff)
        }
        (Some(reserved), Some((marker, _)), heads) => {
            let sources = match state.pending_user_dispatch_source_ids.as_slice() {
                [] => std::slice::from_ref(&reserved),
                sources => sources,
            };
            if reserved == marker.message_id
                && sources == marker.source_message_ids.as_slice()
                && heads.into_iter().flatten().all(|head| {
                    head.message_id != reserved && !head.source_message_ids.contains(&reserved)
                })
                && state
                    .remint_fence
                    .trusts_marker(&remint_fence::namespace(persistence))
                && !clear_fence::refuses(state, &marker)
            {
                Ok(QueueEvidence::DurableHandoff)
            } else {
                Err("agy queue dispatch marker does not confirm the reserved head".into())
            }
        }
        _ => Err("agy queue still awaits a durable head verdict".into()),
    }
}

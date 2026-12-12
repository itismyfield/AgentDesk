use super::*;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem,
    queued_head::{
        QueueIdentity,
        v2::WriterLease,
        v2_types::{AttemptRef, AttemptSource},
    },
};

pub(super) fn inputs(
    primary: u64,
    identity: Option<&QueueIdentity>,
) -> impl Iterator<Item = u64> + '_ {
    let sources = identity.into_iter().flat_map(|q| &q.sources);
    std::iter::once(primary).chain(
        sources
            .map(|s| s.message_id)
            .filter(move |&id| id != primary),
    )
}

pub(super) fn registration(namespace: &str, key: &AttemptRef) -> (AttemptId, Ticket) {
    let id = AttemptId {
        namespace: namespace.into(),
        key: key.attempt.nonce.clone(),
    };
    let ticket = Ticket {
        input: key.identity.primary,
        generation: key.identity.queued_generation,
    };
    (id, ticket)
}

impl Frame {
    pub fn from_prepared(key: &AttemptRef, text: &str) -> Self {
        let offset = match &key.attempt.source {
            AttemptSource::Existing { offset, .. } => *offset,
            AttemptSource::PreSource { .. } => 0,
        };
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&blake3::hash(text.as_bytes()).as_bytes()[..8]);
        Self {
            hash: u64::from_le_bytes(bytes),
            offset,
        }
    }
}

impl ChannelStore {
    pub async fn with_first_key<R>(
        &mut self,
        epoch: u64,
        mailbox: &ChannelMailboxHandle,
        key: &AttemptRef,
        original: &PendingQueueItem,
        issue: impl FnOnce(&AttemptRef, &str, &mut WriterLease) -> R,
    ) -> Result<R, StoreError> {
        let state = self.settlement();
        if epoch != state.epoch() {
            return Err(StoreError::Refused(Refusal::StaleEpoch));
        }
        if original.channel_id != Some(state.channel) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        for input in inputs(original.message_id, Some(&key.identity)) {
            if state.committed.input(input).may_have_sent {
                return Err(StoreError::Refused(Refusal::KeyAlreadyIssued));
            }
            if state.committed.fenced(input) {
                return Err(StoreError::Refused(Refusal::BelowFloor));
            }
        }
        let namespace = self.namespace.clone();
        let inspect = || mailbox.v2_native_reservation(key, original, &namespace);
        let expected = inspect().await.map_err(StoreError::Reservation)?;
        let (attempt, ticket) = registration(&namespace, key);
        let plan = SettlementEvent::Plan {
            attempt: attempt.clone(),
            ticket,
            frame: Frame::from_prepared(key, &expected.1),
        };
        self.commit_new(epoch, plan).await?;
        let valid = inspect().await.is_ok_and(|current| current == expected);
        let command = if valid {
            Command::MarkKeyed
        } else {
            Command::MarkAbandoned
        };
        self.commit_new(epoch, SettlementEvent::Attempt { attempt, command })
            .await?;
        if !valid {
            return Err(StoreError::Reservation(
                "native reservation replaced".into(),
            ));
        }
        let (active, item) = (key.clone(), original.clone());
        let (text, mut lease) = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if owner.native_reservation(&active, &item, &namespace)? != expected {
                    return Err("native reservation replaced".into());
                }
                let clock = || chrono::Utc::now().timestamp_millis().max(0) as u64;
                let permit = owner.arm_bootstrap(&active, clock())?;
                owner.approve_first_key(&active, &clock)?;
                Ok((expected.1, permit.consume(&active)?))
            })
            .await
            .map_err(StoreError::Reservation)?;
        Ok(issue(key, &text, &mut lease))
    }
}

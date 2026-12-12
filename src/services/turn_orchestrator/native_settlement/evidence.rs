use super::*;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem,
    queued_head::{
        v2::WriterLease,
        v2_types::{AttemptRef, AttemptSource},
    },
};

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
        let input = original.message_id;
        let generation = original.queued_generation;
        let held = state.committed.inputs.get(&input);
        if held.is_some_and(|record| record.may_have_sent) {
            return Err(StoreError::Refused(Refusal::KeyAlreadyIssued));
        }
        let namespace = self.namespace.clone();
        let inspect = || mailbox.v2_native_reservation(key, original, &namespace);
        let expected = inspect().await.map_err(StoreError::Reservation)?;
        let offset = match &key.attempt.source {
            AttemptSource::Existing { offset, .. } => *offset,
            AttemptSource::PreSource { .. } => 0,
        };
        let mut bytes = [0; 8];
        bytes.copy_from_slice(&blake3::hash(expected.1.as_bytes()).as_bytes()[..8]);
        let attempt = AttemptId {
            namespace: namespace.clone(),
            key: key.attempt.nonce.clone(),
        };
        let plan = SettlementEvent::Plan {
            attempt: attempt.clone(),
            ticket: Ticket { input, generation },
            frame: Frame {
                hash: u64::from_le_bytes(bytes),
                offset,
            },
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

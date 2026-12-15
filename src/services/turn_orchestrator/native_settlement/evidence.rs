use super::*;
use crate::domain::human_input::native_source::{Episode, Source};
use crate::services::tui_input::human_frame::history::v2::native;
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, PendingQueueItem,
    queued_head::{
        QueueIdentity,
        v2_types::{AttemptRef, AttemptSource},
    },
};
use Refusal::ImportBlocked;
use sha2::{Digest, Sha256};

impl ChannelStore {
    #[cfg(any(test, feature = "test-support"))]
    pub async fn with_first_key<R>(
        &mut self,
        epoch: u64,
        mailbox: &ChannelMailboxHandle,
        key: &AttemptRef,
        original: &PendingQueueItem,
        issue: impl FnOnce(
            &AttemptRef,
            &str,
            &mut crate::services::turn_orchestrator::queued_head::v2::WriterLease,
        ) -> R,
    ) -> Result<R, StoreError> {
        let state = self.settlement();
        if epoch != state.epoch() {
            return Err(StoreError::Refused(Refusal::StaleEpoch));
        }
        if original.channel_id != Some(state.channel) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let namespace = self.namespace.clone();
        let expected = mailbox
            .v2_native_reservation(key, original, &namespace)
            .await
            .map_err(StoreError::Reservation)?;
        let attempt = self
            .plan_reserved_first_key(
                epoch,
                key,
                &expected.frame,
                &expected.followers,
                expected.episode.clone(),
            )
            .await?;
        let valid = mailbox
            .v2_native_reservation(key, original, &namespace)
            .await
            .is_ok_and(|current| current == expected);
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
                Ok((expected.frame, permit.consume(&active)?))
            })
            .await
            .map_err(StoreError::Reservation)?;
        Ok(issue(key, &text, &mut lease))
    }

    pub async fn prepare_first_key(
        &mut self,
        mailbox: &ChannelMailboxHandle,
        key: &AttemptRef,
        original: &PendingQueueItem,
        now: u64,
    ) -> Result<
        (
            AttemptId,
            crate::services::turn_orchestrator::queued_head::v2::EffectPermit,
        ),
        StoreError,
    > {
        let state = self.settlement();
        if original.channel_id != Some(state.channel) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let epoch = state.epoch();
        let namespace = self.namespace.clone();
        let expected = mailbox
            .v2_native_reservation(key, original, &namespace)
            .await
            .map_err(StoreError::Reservation)?;
        let attempt = self
            .plan_reserved_first_key(
                epoch,
                key,
                &expected.frame,
                &expected.followers,
                expected.episode.clone(),
            )
            .await?;
        let (key, original) = (key.clone(), original.clone());
        let armed = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                if owner.native_reservation(&key, &original, &namespace)? != expected {
                    return Err("native reservation replaced".into());
                }
                owner.arm_bootstrap(&key, now)
            })
            .await;
        match armed {
            Ok(permit) => Ok((attempt, permit)),
            Err(error) => {
                self.abandon_unarmed(&attempt).await?;
                Err(StoreError::Reservation(error))
            }
        }
    }

    async fn plan_reserved_first_key(
        &mut self,
        epoch: u64,
        key: &AttemptRef,
        frame: &str,
        followers: &[QueueIdentity],
        owning_episode: Option<Episode>,
    ) -> Result<AttemptId, StoreError> {
        let state = self.settlement();
        let key_json =
            serde_json::to_value(key).map_err(|e| StoreError::Reservation(e.to_string()))?;
        let attribution = Attribution {
            key: key.clone(),
            followers: followers.to_vec(),
            owning_episode: owning_episode.clone(),
            history_digest: None,
            live: Some(Box::new(LiveRegistration {
                ticket: native::Ticket {
                    key: key_json,
                    channel_id: state.channel(),
                    source: None,
                    owning_episode,
                    extra: Default::default(),
                },
                exact_frame_hash: format!("{:x}", Sha256::digest(frame.as_bytes())),
                frame_class_hash: format!("{:x}", Sha256::digest(frame.trim().as_bytes())),
                receipts: Vec::new(),
                queue_refusal: None,
                source_grant: None,
                planned_epoch: epoch,
            })),
        };
        for input in attribution.originals() {
            state
                .committed
                .check_floor(input)
                .map_err(StoreError::Refused)?;
            if state
                .committed
                .inputs
                .get(&input)
                .is_some_and(|held| held.may_have_sent || held.delivered.is_some())
            {
                return Err(StoreError::Refused(Refusal::KeyAlreadyIssued));
            }
        }
        let (attempt, ticket) = attribution.ids(&self.namespace);
        let plan = SettlementEvent::Plan {
            attempt: attempt.clone(),
            ticket,
            frame: attribution.frame(Sha256::digest(frame.as_bytes()).into()),
            attribution: Some(Box::new(attribution)),
        };
        self.commit_new(epoch, plan).await?;
        Ok(attempt)
    }

    pub async fn authorize_first_key(&mut self, attempt: &AttemptId) -> Result<(), StoreError> {
        if self
            .settlement()
            .clear_fence()
            .is_some_and(|clear| !clear.confirmed())
        {
            return Err(StoreError::Refused(Refusal::AdmissionHeld));
        }
        let current = self
            .settlement()
            .attempt(attempt)
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        if current
            .attribution
            .as_ref()
            .and_then(|a| a.live.as_ref())
            .is_some_and(|a| a.source_grant.is_some())
        {
            return Err(StoreError::Refused(Refusal::AdmissionHeld));
        }
        if let Some(source) = current.phase.source() {
            self.check_source_owner(attempt, None)?;
            if self
                .source_route(&source.source)
                .is_some_and(|route| route.seal.is_some())
            {
                return Err(StoreError::Refused(Refusal::AdmissionHeld));
            }
        }
        self.commit_new(
            self.settlement().epoch(),
            SettlementEvent::Attempt {
                attempt: attempt.clone(),
                command: Command::MarkKeyed,
            },
        )
        .await
    }

    #[cfg(unix)]
    pub fn restart_holds_ingress(&self) -> bool {
        let state = self.settlement();
        state.clear_fence().is_some_and(|clear| !clear.confirmed())
            || state.attempts().any(|(_, attempt)| {
                let Some(live) = attempt
                    .attribution
                    .as_ref()
                    .and_then(|attr| attr.live.as_ref())
                else {
                    return false;
                };
                live.planned_epoch < state.epoch()
                    && !matches!(
                        attempt.phase,
                        AttemptPhase::NotSent { .. }
                            | AttemptPhase::Abandoned { .. }
                            | AttemptPhase::Retired { .. }
                    )
            })
    }

    #[cfg(unix)]
    pub async fn revoke_waiting_reservation(
        &mut self,
        mailbox: &ChannelMailboxHandle,
        selected: Option<u64>,
    ) -> Result<(), StoreError> {
        let key = mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .map(|owner| owner.native_cancel_reservation(selected))
                    .transpose()
                    .map(Option::flatten)
            })
            .await
            .map_err(StoreError::Reservation)?;
        let Some(key) = key else {
            return Ok(());
        };
        let Some((id, members, ticket, restored, abandoned)) =
            self.settlement().attempts().find_map(|(id, attempt)| {
                let attr = attempt.attribution.as_ref()?;
                let live = attr.live.as_ref()?;
                if attr.key != key {
                    return None;
                }
                let abandoned = matches!(attempt.phase, AttemptPhase::Abandoned { .. })
                    && matches!(&live.queue_refusal, Some(NoKeyQueueDebt::Interrupted));
                (abandoned
                    || matches!(
                        attempt.phase,
                        AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                    ))
                .then(|| {
                    (
                        id.clone(),
                        attr.members().cloned().collect::<Vec<_>>(),
                        live.ticket.clone(),
                        live.planned_epoch < self.settlement().epoch(),
                        abandoned,
                    )
                })
            })
        else {
            return Ok(());
        };
        if !abandoned {
            self.commit_event(SettlementEvent::AbandonNativeUnkeyed(NativeUnissued {
                attempt: id.clone(),
                restored,
            }))
            .await?;
        }
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native queue owner unavailable")?
                    .recover_native_no_key(&key, &members, &ticket, None)
            })
            .await
            .map_err(StoreError::Reservation)?;
        self.ack_no_first_key(&id).await
    }

    #[cfg(unix)]
    pub fn confirm_no_first_key<'a>(
        &'a mut self,
        attempt: &AttemptId,
        proof: &crate::services::claude_tui::owner_input::NotSentProof,
    ) -> impl std::future::Future<Output = Result<(), StoreError>> + Send + use<'a> {
        let refusal = self
            .native_ticket(attempt)
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))
            .and_then(|ticket| {
                if proof.channel() != ticket.channel_id || !proof.matches_attempt(&ticket.key) {
                    return Err(StoreError::Refused(Refusal::ForeignSource));
                }
                Ok(NativeRefusal {
                    attempt: attempt.clone(),
                    reason: proof.reason().to_owned(),
                })
            });
        async move {
            self.commit_event(SettlementEvent::ConfirmNativeRefusal(refusal?))
                .await
                .map(|_| ())
        }
    }

    #[cfg(unix)]
    pub async fn ack_no_first_key(&mut self, attempt: &AttemptId) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::AckNativeRefusal(attempt.clone()))
            .await
            .map(|_| ())
    }

    #[cfg(unix)]
    pub async fn retain_native_custody(
        &self,
        mailbox: &ChannelMailboxHandle,
        id: &AttemptId,
    ) -> Result<(), StoreError> {
        let input = self
            .settlement()
            .attempt(id)
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        if !input.phase.unresolved() || !input.phase.may_have_sent() {
            return Ok(());
        }
        let attr = input
            .attribution
            .as_ref()
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        let (key, originals) = (
            attr.key.clone(),
            attr.members().cloned().collect::<Vec<_>>(),
        );
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native queue owner unavailable")?
                    .retain_native_custody(&key, &originals)
            })
            .await
            .map_err(StoreError::Reservation)
    }

    #[cfg(unix)]
    pub async fn recover_no_first_keys(
        &mut self,
        mailbox: &ChannelMailboxHandle,
    ) -> Result<(), StoreError> {
        let live = self
            .settlement()
            .attempts()
            .filter(|(_, input)| {
                input.phase.unresolved()
                    && input.phase.may_have_sent()
                    && input
                        .attribution
                        .as_ref()
                        .is_some_and(|attr| attr.live.is_some())
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in live {
            self.retain_native_custody(mailbox, &id).await?;
        }
        let previous_epoch: Vec<_> = self
            .settlement()
            .committed
            .attempts
            .iter()
            .filter_map(|(id, a)| {
                let live = a.attribution.as_ref()?.live.as_ref()?;
                (live.planned_epoch != 0
                    && live.planned_epoch < self.settlement().epoch()
                    && matches!(
                        a.phase,
                        AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                    )
                    && !self
                        .settlement()
                        .committed
                        .clear
                        .as_ref()
                        .is_some_and(|clear| {
                            clear.withholds_wake(id)
                                || a.originals().any(|input| clear.protects_input(input))
                        })
                    && !self.settlement().committed.controls.has_intent(id)
                    && !a
                        .originals()
                        .any(|input| self.settlement().committed.controls.cancelled(input)))
                .then(|| id.clone())
            })
            .collect();
        for id in previous_epoch {
            self.commit_event(SettlementEvent::AbandonNativeUnkeyed(NativeUnissued {
                attempt: id,
                restored: true,
            }))
            .await?;
        }
        let outstanding: Vec<_> = self
            .settlement()
            .committed
            .attempts
            .iter()
            .filter_map(|(id, a)| {
                let attribution = a.attribution.as_ref()?;
                let live = attribution.live.as_ref()?;
                let debt = live.queue_refusal.as_ref()?;
                let reason = match debt {
                    NoKeyQueueDebt::Refused(reason) => Some(reason.clone()),
                    NoKeyQueueDebt::Interrupted => None,
                };
                Some((
                    id.clone(),
                    attribution.key.clone(),
                    attribution.members().cloned().collect::<Vec<_>>(),
                    live.ticket.clone(),
                    reason,
                ))
            })
            .collect();
        for (id, key, members, ticket, reason) in outstanding {
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("native queue owner unavailable")?
                        .recover_native_no_key(&key, &members, &ticket, reason)
                })
                .await
                .map_err(StoreError::Reservation)?;
            self.ack_no_first_key(&id).await?;
        }
        Ok(())
    }

    #[cfg(unix)]
    pub async fn abandon_unarmed(&mut self, attempt: &AttemptId) -> Result<(), StoreError> {
        self.commit_event(SettlementEvent::AbandonNativeUnkeyed(NativeUnissued {
            attempt: attempt.clone(),
            restored: false,
        }))
        .await
        .map(|_| ())
    }

    pub fn native_ticket(&self, attempt: &AttemptId) -> Option<native::Ticket> {
        Some(
            self.settlement()
                .attempt(attempt)?
                .attribution
                .as_ref()?
                .live
                .as_ref()?
                .ticket
                .clone(),
        )
    }

    #[cfg(unix)]
    pub fn native_evidence_registrations(&self) -> Vec<native::Shared> {
        self.settlement()
            .committed
            .attempts
            .iter()
            .filter_map(|(id, attempt)| {
                let live = attempt.attribution.as_ref()?.live.as_ref()?;
                Some(std::sync::Arc::new(native::EvidenceRegistration {
                    namespace: id.namespace.clone(),
                    ticket: live.ticket.clone(),
                    frame_hash: live.frame_class_hash.clone(),
                    exact_frame_hash: live.exact_frame_hash.clone(),
                    devices: Vec::new(),
                    receipts: live.receipts.iter().map(|(uuid, _)| uuid.clone()).collect(),
                    candidate: matches!(
                        attempt.phase,
                        AttemptPhase::Keyed { .. } | AttemptPhase::Receipted { .. }
                    ),
                    not_sent: matches!(attempt.phase, AttemptPhase::NotSent { .. }),
                    barrier: attempt.phase.barrier().and_then(Barrier::observed),
                }))
            })
            .collect()
    }

    #[cfg(unix)]
    pub async fn bind_exact_source(
        &mut self,
        attempt: &AttemptId,
        source: Source,
        source_ordinal: u64,
        through: u64,
        authority: Option<(super::SourceBinding, Option<super::SourceRelease>)>,
    ) -> Result<(), StoreError> {
        if self.is_activated() != authority.is_some() {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let ticket = self
            .native_ticket(attempt)
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        source
            .validate(&ticket.key)
            .map_err(StoreError::Reservation)?;
        let Some(generation) = self.settlement().attempt(attempt).map(|current| {
            ticket
                .owning_episode
                .as_ref()
                .map_or(current.ticket.generation, |e| e.generation)
        }) else {
            return Err(StoreError::Refused(Refusal::UnknownAttempt));
        };
        let handle = SourceHandle {
            owner: ticket.channel_id,
            source: SourceId {
                path: source
                    .transcript
                    .to_str()
                    .ok_or(StoreError::Refused(Refusal::ForeignSource))?
                    .into(),
                ino: source.file[1],
            },
            generation,
            range: [source.offset, through],
            ordinal: source_ordinal,
        };
        self.commit_event(SettlementEvent::BindExactSource {
            attempt: attempt.clone(),
            handle,
            source,
            authority: authority.map(Box::new),
        })
        .await
        .map(|_| ())
    }

    #[cfg(unix)]
    pub async fn record_exact_receipt(
        &mut self,
        attempt: &AttemptId,
        ticket: &native::Ticket,
        receipt: Receipt,
        uuid: &str,
        exact_frame_hash: &str,
        through: u64,
    ) -> Result<bool, StoreError> {
        self.check_source_owner(attempt, Some((receipt.row, through)))?;
        let live = self
            .settlement()
            .attempt(attempt)
            .and_then(|a| a.attribution.as_ref())
            .and_then(|a| a.live.as_ref())
            .ok_or(StoreError::Refused(Refusal::UnknownAttempt))?;
        if &live.ticket != ticket || live.exact_frame_hash != exact_frame_hash {
            return Err(StoreError::Refused(Refusal::ReceiptConflict));
        }
        self.commit_event(SettlementEvent::RecordExactMembership {
            attempt: attempt.clone(),
            receipt,
            uuid: uuid.into(),
            through,
        })
        .await
        .map(|revision| revision.is_some())
    }

    #[cfg(unix)]
    pub async fn commit_observed_barrier(
        &mut self,
        attempt: &AttemptId,
        ticket: &native::Ticket,
        proof: Barrier,
    ) -> Result<(), StoreError> {
        if self.native_ticket(attempt).as_ref() != Some(ticket) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        let through = proof
            .observed_through()
            .ok_or(StoreError::Refused(Refusal::UnprovenSupersession))?;
        self.check_source_owner(attempt, Some((through, through)))?;
        self.commit_event(SettlementEvent::RecordObservedBarrier {
            attempt: attempt.clone(),
            proof,
            through,
        })
        .await
        .map(|_| ())
    }

    #[cfg(unix)]
    pub async fn advance_source(
        &mut self,
        attempt: &AttemptId,
        ticket: &native::Ticket,
        through: u64,
    ) -> Result<(), StoreError> {
        if self.native_ticket(attempt).as_ref() != Some(ticket) {
            return Err(StoreError::Refused(Refusal::ForeignSource));
        }
        self.check_source_owner(attempt, Some((through, through)))?;
        self.commit_event(SettlementEvent::AdvanceExactSource {
            attempt: attempt.clone(),
            through,
        })
        .await
        .map(|_| ())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub key: AttemptRef,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub followers: Vec<QueueIdentity>,
    pub owning_episode: Option<Episode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) live: Option<Box<LiveRegistration>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LiveRegistration {
    pub(super) ticket: native::Ticket,
    exact_frame_hash: String,
    frame_class_hash: String,
    pub(super) receipts: Vec<(String, Receipt)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) queue_refusal: Option<NoKeyQueueDebt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) source_grant: Option<super::SourceGrant>,
    #[serde(default)]
    pub(super) planned_epoch: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum NoKeyQueueDebt {
    Refused(String),
    Interrupted,
}

impl Attribution {
    fn members(&self) -> impl Iterator<Item = &QueueIdentity> {
        std::iter::once(&self.key.identity).chain(&self.followers)
    }

    pub(super) fn originals(&self) -> impl Iterator<Item = u64> + '_ {
        self.members()
            .flat_map(|m| &m.sources)
            .map(|s| s.message_id)
    }

    fn ids(&self, namespace: &str) -> (AttemptId, Ticket) {
        let q = &self.key.identity;
        (
            AttemptId {
                namespace: namespace.into(),
                key: self.key.attempt.nonce.clone(),
            },
            Ticket {
                input: q.primary,
                generation: q.queued_generation,
            },
        )
    }

    fn frame(&self, digest: [u8; 32]) -> Frame {
        let offset = match &self.key.attempt.source {
            AttemptSource::Existing { offset, .. } => *offset,
            AttemptSource::PreSource { .. } => 0,
        };
        Frame {
            hash: FrameHash::Sha256(digest),
            offset,
        }
    }

    pub(super) fn validate(&self, id: &AttemptId, ticket: Ticket) -> Result<(), Refusal> {
        let attempt = &self.key.attempt;
        let mut inputs = BTreeSet::new();
        if id.key.trim().is_empty()
            || id.namespace.trim().is_empty()
            || id.namespace.split('/').next() != Some(attempt.provider.as_str())
            || self.ids(&id.namespace) != (id.clone(), ticket)
            || self.members().any(|member| {
                !member.sources.iter().any(|s| {
                    s.message_id == member.primary
                        && s.queued_generation == member.queued_generation
                }) || member
                    .sources
                    .iter()
                    .any(|s| s.message_id == 0 || !inputs.insert(s.message_id))
            })
        {
            return Err(ImportBlocked);
        }
        if let Some(episode) = &self.owning_episode {
            native::Intent::Primary(episode.clone())
                .episode(ticket.input)
                .map_err(|_| ImportBlocked)?;
        }
        Ok(())
    }
}

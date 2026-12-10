//! Scheduled fires can settle from a durable refusal of their exact original.
use super::*;
use crate::services::discord::health::health_port::owner_input::OwnerInput;
use source_admission::{TurnBind, digest};
use std::collections::BTreeMap;

impl SnapshotV2 {
    /// Keep only the scheduled tickets and context digests before their binds are removed.
    pub(super) fn scheduled_refusal_receipts<'a>(
        &self,
        originals: impl Iterator<Item = &'a PendingQueueItem>,
        attempt: Option<&AttemptIdentity>,
    ) -> Option<BTreeMap<String, String>> {
        let members: Vec<_> = originals.map(refused::refused_member).collect();
        let receipts: BTreeMap<_, _> = self
            .admission_binds
            .iter()
            .filter_map(|bind| {
                let execution = bind.context.as_ref()?.execution.as_ref()?;
                let (_, fingerprint) = bind.receipt.rsplit_once(':')?;
                let exact = match (&bind.at, attempt) {
                    (BindAt::Queued { index, item }, None) => {
                        members.get(*index).is_some_and(|member| {
                            member.fingerprint == fingerprint && item == fingerprint
                        })
                    }
                    (
                        BindAt::Attempt {
                            identity,
                            attempt: bound,
                        },
                        Some(attempt),
                    ) => {
                        bound == attempt
                            && members.iter().any(|member| {
                                member.fingerprint == fingerprint && member.identity == *identity
                            })
                    }
                    _ => false,
                };
                (exact && execution["origin"] == "scheduled")
                    .then(|| (bind.receipt.clone(), digest(execution)))
            })
            .collect();
        (!receipts.is_empty()).then_some(receipts)
    }
}

impl ChannelMailboxHandle {
    pub(crate) async fn v2_scheduled_rejection(
        &self,
        input: &OwnerInput,
    ) -> Result<Option<String>, String> {
        let original: PendingQueueItem = serde_json::from_value(input.original.clone())
            .map_err(|error| format!("stored original: {error}"))?;
        let turn = format!("discord:{}:{}", input.channel, original.message_id);
        if input.context["origin"] != "scheduled"
            || input.context["provider"] != input.provider
            || input.context["turn_id"] != turn
            || original.channel_id != Some(input.channel)
        {
            return Err("scheduled owner context mismatch".into());
        }
        let input = input.clone();
        self.v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("owner not adopted")?;
            if owner.snapshot.namespace.as_deref() != Some(input.namespace.as_str()) {
                return Err("owner namespace mismatch".into());
            }
            owner.scheduled_rejection(&input, &original)
        })
        .await
    }
}

impl Owner {
    fn scheduled_rejection(
        &self,
        input: &OwnerInput,
        original: &PendingQueueItem,
    ) -> Result<Option<String>, String> {
        let ticket = Ticket::new(&input.ticket)?;
        let turn = self.exact_turn(&ticket, original)?;
        if matches!(
            turn,
            TurnBind::Absent | TurnBind::Armed(_) | TurnBind::Settled(_)
        ) {
            return Ok(None);
        }
        let snapshot = &self.snapshot;
        let receipt = ticket.receipt(original);
        let member = refused::refused_member(original);
        let matches_attempt = |attempt: Option<&AttemptIdentity>| {
            attempt.is_none_or(|attempt| attempt.provider == input.provider)
                && input.bind.as_ref().is_none_or(|bind| {
                    bind["turn_id"] == input.context["turn_id"]
                        && attempt.is_some_and(|attempt| bind["attempt"] == attempt.nonce)
                })
        };
        let binds = || {
            snapshot
                .admission_binds
                .iter()
                .filter(|b| b.receipt == receipt)
        };
        let retained = snapshot.retained_inputs.iter().find_map(|row| {
            let RetainedReason::Rejected { reason, .. } = &row.reason else {
                return None;
            };
            let attempt = row.input.attempt.as_ref();
            if !matches!(row.disposition, Some(RetainedDisposition::KnownNotSent))
                || row.input.phase != HeadPhase::Reserved
                || !matches_attempt(attempt)
                || !row
                    .input
                    .members()
                    .any(|item| refused::refused_member(item) == member)
            {
                return None;
            }
            let exact = binds().any(|bind| {
                let context = bind.context.as_ref().and_then(|c| c.execution.as_ref());
                context == Some(&input.context)
                    && match (&bind.at, attempt) {
                        (BindAt::Opaque, None) => {
                            reason.starts_with("readiness_cap: ")
                                || reason.starts_with("start_rejected: ")
                        }
                        (
                            BindAt::Attempt {
                                identity,
                                attempt: bound,
                            },
                            Some(attempt),
                        ) => {
                            *identity == member.identity
                                && bound == attempt
                                && retained::permanently_refused(row)
                        }
                        _ => false,
                    }
            });
            exact.then(|| reason.clone())
        });
        if retained.is_some() || binds().next().is_some() {
            return Ok(retained);
        }

        // A legacy refusal has no saved context. Its committed ticket and canonical member must
        // still name the unique reserved Discord source checked against the fire's logical turn.
        let context_digest = digest(&input.context);
        let matches_refusal =
            |members: &[RefusedMember], receipts: Option<&BTreeMap<String, String>>| {
                members.contains(&member)
                    && receipts.is_none_or(|saved| saved.get(&receipt) == Some(&context_digest))
            };
        let front = snapshot.refused_fronts.iter().find(|row| {
            matches_attempt(None) && matches_refusal(&row.members, row.scheduled_receipts.as_ref())
        });
        let attempted = snapshot.refused_inputs.iter().find(|row| {
            matches_attempt(Some(&row.input.attempt))
                && matches_refusal(&row.members, row.scheduled_receipts.as_ref())
        });
        Ok(front
            .map(|row| row.reason.clone())
            .or_else(|| attempted.map(|row| row.reason.clone())))
    }
}

//! Preserve scheduled refusal receipts when admission binds are removed.
use super::*;
use source_admission::digest;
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

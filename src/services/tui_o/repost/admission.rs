#[cfg(any(test, feature = "test-support"))]
mod test_support;

use std::collections::BTreeSet;
use std::io;

use sqlx::PgPool;

use super::identity::{IDENTITY_VERSION, PieceKey, SPLIT_VERSION, payload_sha256, piece_of};
use super::o_piece_attempts::AttemptResult;
use super::o_piece_delivery::{self, AdmitOutcome, AdmittedBy, Failure, LedgerError, NewDelivery};
use super::provenance::{ProvenanceEntry, ProvenanceLog};
use crate::services::tui_o::shadow::UnitKey;
use crate::services::tui_o::store::ledger::{PieceOutcome, PieceRecord};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OriginalAttempt {
    #[cfg(any(test, feature = "test-support"))]
    pub serial: u64,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) serial: u64,
    pub key: PieceKey,
    #[cfg(any(test, feature = "test-support"))]
    pub payload: String,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) payload: String,
    #[cfg(any(test, feature = "test-support"))]
    pub anchor: u64,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) anchor: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BacklogReason {
    BeforeActivation,
    NoIntent,
    IntentMismatch,
    NotRepostable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Candidate {
    Eligible(OriginalAttempt),
    Backlog(BacklogReason),
    Settled,
}

pub fn classify(
    serial: u64,
    record: &PieceRecord,
    provenance: &super::provenance::Provenance,
) -> Candidate {
    if record.local_retry.is_some() {
        return Candidate::Settled;
    }
    match record.outcome {
        None
        | Some(PieceOutcome::NotFound)
        | Some(PieceOutcome::Ambiguous(_))
        | Some(PieceOutcome::Unresolved(_)) => {}
        Some(PieceOutcome::Posted(_) | PieceOutcome::Rejected(_) | PieceOutcome::NotSent) => {
            return Candidate::Settled;
        }
    }
    if provenance.started(serial) {
        return Candidate::Settled;
    }
    let Some(key) = piece_of(record) else {
        return Candidate::Backlog(BacklogReason::NotRepostable);
    };
    let activated = provenance.activation();
    let Some(activated) = activated else {
        return Candidate::Backlog(BacklogReason::BeforeActivation);
    };
    let Some(intent) = provenance.intent(serial) else {
        let before = serial < activated.frontier;
        return Candidate::Backlog(if before {
            BacklogReason::BeforeActivation
        } else {
            BacklogReason::NoIntent
        });
    };
    if !provenance.sent_while_on(serial, intent.generation) {
        return Candidate::Backlog(BacklogReason::BeforeActivation);
    }
    if intent.key.as_ref() != Some(&key) || intent.payload_sha256 != payload_sha256(&record.payload)
    {
        return Candidate::Backlog(BacklogReason::IntentMismatch);
    }
    Candidate::Eligible(OriginalAttempt {
        serial,
        key,
        payload: record.payload.clone(),
        anchor: record.anchor_id,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BacklogEntry {
    #[cfg(any(test, feature = "test-support"))]
    pub serial: u64,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) serial: u64,
    pub(crate) unit_key: UnitKey,
    pub(crate) piece_index: u32,
    pub(crate) reason: BacklogReason,
}

pub fn report_backlog<'r>(
    log: &mut ProvenanceLog,
    latest: impl IntoIterator<Item = (u64, &'r PieceRecord)>,
) -> io::Result<Vec<BacklogEntry>> {
    let state = log.state();
    let Some(activation) = state.activation() else {
        return Ok(Vec::new());
    };
    let entries: Vec<_> = latest
        .into_iter()
        .filter(|(serial, _)| !state.reported(*serial))
        .filter_map(|(serial, record)| match classify(serial, record, state) {
            Candidate::Backlog(reason) => Some(BacklogEntry {
                serial,
                unit_key: record.unit_key.clone(),
                piece_index: record.piece_index,
                reason,
            }),
            Candidate::Eligible(_) | Candidate::Settled => None,
        })
        .collect();
    if !entries.is_empty() {
        log.append(ProvenanceEntry::BacklogReported {
            generation: activation.generation,
            serials: entries.iter().map(|entry| entry.serial).collect(),
        })?;
    }
    Ok(entries)
}

#[derive(Debug)]
pub enum AdoptError {
    Sidecar(io::Error),
    Ledger(LedgerError),
    Missing(u64),
}

impl From<io::Error> for AdoptError {
    fn from(error: io::Error) -> Self {
        Self::Sidecar(error)
    }
}

impl From<LedgerError> for AdoptError {
    fn from(error: LedgerError) -> Self {
        Self::Ledger(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriorBudget {
    Known { counted_posts: u32 },
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedRejected {
    pub(crate) rejected_serial: u64,
    pub(crate) key: PieceKey,
    pub(crate) payload: String,
    pub(crate) anchor: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmittedKeys {
    Known(BTreeSet<PieceKey>),
    Unreadable(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginalGate {
    SendLocal,
    SendPgManaged,
    Admitted,
    Unknown,
}

impl AdmittedKeys {
    #[cfg(any(test, feature = "test-support"))]
    pub fn original_for_test(&self, unit_key: &UnitKey, piece_index: u32) -> OriginalGate {
        self.original(unit_key, piece_index)
    }

    pub(crate) fn original(&self, unit_key: &UnitKey, piece_index: u32) -> OriginalGate {
        let Some(key) = PieceKey::new(unit_key.clone(), piece_index) else {
            return OriginalGate::SendLocal;
        };
        match self {
            Self::Known(keys) if keys.contains(&key) => OriginalGate::Admitted,
            Self::Known(_) => OriginalGate::SendLocal,
            Self::Unreadable(_) => OriginalGate::Unknown,
        }
    }

    pub(crate) fn insert(&mut self, key: PieceKey) {
        if let Self::Known(keys) = self {
            keys.insert(key);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn posted_receipts<'r>(
    records: impl IntoIterator<Item = &'r PieceRecord>,
    admitted: &BTreeSet<PieceKey>,
) -> Vec<(PieceKey, u64)> {
    let posted = records
        .into_iter()
        .filter_map(|record| match record.outcome {
            Some(PieceOutcome::Posted(message)) => Some((piece_of(record)?, message)),
            _ => None,
        });
    posted.filter(|(key, _)| admitted.contains(key)).collect()
}

pub struct Admitter<'a> {
    pool: &'a PgPool,
    node: &'a str,
    sender_id: u64,
}

impl<'a> Admitter<'a> {
    pub fn new(pool: &'a PgPool, node: &'a str, sender_id: u64) -> Self {
        Self {
            pool,
            node,
            sender_id,
        }
    }

    fn delivery(&self, key: &PieceKey, payload: &str, anchor: u64, serial: u64) -> NewDelivery {
        NewDelivery {
            key: key.clone(),
            payload: payload.to_owned(),
            payload_sha256: payload_sha256(payload),
            identity_version: IDENTITY_VERSION,
            split_version: SPLIT_VERSION,
            original_anchor: anchor,
            sender_id: self.sender_id,
            admitted_by: AdmittedBy::Uncertain,
            origin_serial: serial,
            origin_node: self.node.to_owned(),
            original: AttemptResult::Uncertain,
            prior_retries: 0,
            failure: None,
        }
    }

    pub async fn adopt_uncertain(
        &self,
        log: &mut ProvenanceLog,
        original: &OriginalAttempt,
    ) -> Result<AdmitOutcome, AdoptError> {
        let serial = original.serial;
        if !log.state().started(serial) {
            log.append(ProvenanceEntry::AdmissionPending { serial })?;
        }
        let new = self.delivery(&original.key, &original.payload, original.anchor, serial);
        let outcome = o_piece_delivery::admit(self.pool, &new).await?;
        if matches!(
            &outcome,
            AdmitOutcome::Admitted(_) | AdmitOutcome::Existing(_)
        ) {
            log.append(ProvenanceEntry::Admitted { serial })?;
        }
        Ok(outcome)
    }

    pub(crate) async fn resume_pending<'r>(
        &self,
        log: &mut ProvenanceLog,
        record: impl Fn(u64) -> Option<&'r PieceRecord>,
    ) -> Vec<(u64, Result<AdmitOutcome, AdoptError>)> {
        let pending: Vec<u64> = log.state().pending().collect();
        let mut results = Vec::with_capacity(pending.len());
        for serial in pending {
            let original = record(serial).and_then(|record| {
                Some(OriginalAttempt {
                    serial,
                    key: piece_of(record)?,
                    payload: record.payload.clone(),
                    anchor: record.anchor_id,
                })
            });
            let result = match original {
                Some(original) => self.adopt_uncertain(log, &original).await,
                None => Err(AdoptError::Missing(serial)),
            };
            results.push((serial, result));
        }
        results
    }

    pub(crate) async fn adopt_operator(
        &self,
        approved: &ApprovedRejected,
        prior: PriorBudget,
    ) -> Result<AdmitOutcome, LedgerError> {
        let mut new = self.delivery(
            &approved.key,
            &approved.payload,
            approved.anchor,
            approved.rejected_serial,
        );
        new.admitted_by = AdmittedBy::Operator;
        new.original = AttemptResult::Rejected;
        match prior {
            PriorBudget::Known { counted_posts } => {
                new.prior_retries = counted_posts.saturating_sub(1);
            }
            PriorBudget::Unknown => new.failure = Some(Failure::CapUnknown),
        }
        o_piece_delivery::admit(self.pool, &new).await
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn admitted_keys_for_test(&self, channel_id: u64) -> AdmittedKeys {
        self.admitted_keys(channel_id).await
    }

    pub(crate) async fn admitted_keys(&self, channel_id: u64) -> AdmittedKeys {
        match o_piece_delivery::admitted_keys(self.pool, channel_id).await {
            Ok(keys) => AdmittedKeys::Known(keys.into_iter().collect()),
            Err(error) => AdmittedKeys::Unreadable(error.to_string()),
        }
    }
}

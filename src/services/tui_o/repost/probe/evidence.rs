use tokio::time::{Duration, Instant};

use super::matcher::ObservedMessage;
use crate::services::tui_o::payload::{echo_text, payload_sha256};
use crate::services::tui_o::repost::o_piece_attempts::AttemptRow;
use crate::services::tui_o::repost::o_piece_delivery::{DeliveryRow, PieceKey};
use crate::services::tui_o::store::agy_delivery::HistoryFloor;

pub const MATCHER_VERSION: i32 = 3;
pub const FIRST_PASS_AFTER: Duration = Duration::from_secs(10);
pub const SECOND_PASS_AFTER: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunScope {
    pub holder: String,
    pub run: String,
    pub credentials: String,
    pub evidence_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceScope {
    pub key: PieceKey,
    pub payload_sha256: String,
    pub echo_sha256: String,
    pub sender_id: u64,
    pub identity_version: i32,
    pub split_version: i32,
    pub matcher_version: i32,
    pub row_revision: i64,
    pub checked_slots: Vec<u8>,
    pub original_anchor: u64,
    pub run: RunScope,
}

impl EvidenceScope {
    pub fn of(row: &DeliveryRow, attempts: &[AttemptRow], run: &RunScope) -> Result<Self, u8> {
        if let Some(open) = attempts.iter().find(|attempt| attempt.result.is_none()) {
            return Err(open.slot);
        }
        Ok(Self {
            key: row.key.clone(),
            payload_sha256: row.payload_sha256.clone(),
            echo_sha256: payload_sha256(echo_text(&row.payload)),
            sender_id: row.sender_id,
            identity_version: row.identity_version,
            split_version: row.split_version,
            matcher_version: MATCHER_VERSION,
            row_revision: row.revision,
            checked_slots: attempts.iter().map(|attempt| attempt.slot).collect(),
            original_anchor: row.original_anchor,
            run: run.clone(),
        })
    }

    pub(crate) fn additional_sent(&self) -> bool {
        self.checked_slots.iter().any(|slot| *slot > 0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PermissionProof {
    message_id: Option<u64>,
    credentials: String,
}

impl PermissionProof {
    pub(super) fn verify(
        scope: &EvidenceScope,
        requested: u64,
        read: &ObservedMessage,
    ) -> Option<Self> {
        let proven = read.id == requested
            && read.channel_id == scope.key.unit().channel_id
            && read.author_id == scope.sender_id;
        proven.then(|| Self {
            message_id: Some(requested),
            credentials: scope.run.credentials.clone(),
        })
    }

    pub(super) fn recorded(
        scope: &EvidenceScope,
        floor: HistoryFloor,
        read: Option<&ObservedMessage>,
    ) -> Option<Self> {
        let message_id = match (floor, read) {
            (HistoryFloor::Empty, None) if scope.original_anchor == 0 => None,
            (HistoryFloor::After(id), Some(read))
                if read.id == id.get()
                    && read.channel_id == scope.key.unit().channel_id
                    && read.id > scope.original_anchor =>
            {
                Some(read.id)
            }
            _ => return None,
        };
        Some(Self {
            message_id,
            credentials: scope.run.credentials.clone(),
        })
    }

    pub(crate) fn message_id(&self) -> Option<u64> {
        self.message_id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompletedPass {
    scope: EvidenceScope,
    number: u8,
    upper: Option<u64>,
    started_at: Instant,
    completed_at: Instant,
    proof: PermissionProof,
}

impl CompletedPass {
    pub(super) fn new(
        scope: EvidenceScope,
        number: u8,
        upper: Option<u64>,
        started_at: Instant,
        proof: PermissionProof,
    ) -> Self {
        Self {
            scope,
            number,
            upper,
            started_at,
            completed_at: Instant::now(),
            proof,
        }
    }

    pub(crate) fn completed_at(&self) -> Instant {
        self.completed_at
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct NotFoundEvidence {
    passes: [CompletedPass; 2],
}

impl NotFoundEvidence {
    pub(super) fn from_passes(
        settled_at: Instant,
        first: CompletedPass,
        second: CompletedPass,
    ) -> Option<Self> {
        let timed = first.started_at >= settled_at + FIRST_PASS_AFTER
            && second.started_at >= first.completed_at + SECOND_PASS_AFTER;
        let paired = (first.number, second.number) == (1, 2)
            && first.scope == second.scope
            && first.proof.credentials == first.scope.run.credentials
            && second.proof.credentials == second.scope.run.credentials;
        (timed && paired).then_some(Self {
            passes: [first, second],
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn scope_for_test(&self) -> &EvidenceScope {
        self.scope()
    }

    pub(crate) fn scope(&self) -> &EvidenceScope {
        &self.passes[0].scope
    }

    pub(crate) fn validate_current(
        &self,
        row: &DeliveryRow,
        attempts: &[AttemptRow],
        run: &RunScope,
    ) -> bool {
        EvidenceScope::of(row, attempts, run).is_ok_and(|now| now == *self.scope())
    }
}

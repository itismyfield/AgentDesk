use std::sync::{Arc, LazyLock};

use chrono::{DateTime, Utc};

use super::input_notices::NoticeOrigin;
use super::{LocalRetryMark, PieceOutcome};
use crate::services::tui_o::shadow::{THINKING_LABEL, UnitKey, UnitKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceRecord {
    pub unit_key: UnitKey,
    pub piece_index: u32,
    pub posted_payload_nonblank: bool,
    pub posted_payload_thinking: bool,
    pub anchor_id: u64,
    pub epoch: u64,
    pub outcome: Option<PieceOutcome>,
    pub(in crate::services::tui_o) details: Arc<PieceDetails>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PieceDetails {
    pub prepared_at: DateTime<Utc>,
    pub outcome_at: Option<DateTime<Utc>>,
    pub tool_card_members: Vec<String>,
    pub payload: String,
    pub nonce: Option<String>,
    pub local_retry: Option<LocalRetryMark>,
    pub summary: Option<crate::services::turn_summary_line::Outcome>,
    pub notice_origin: Option<Box<NoticeOrigin>>,
    pub retry_at: Option<DateTime<Utc>>,
}

impl std::ops::Deref for PieceRecord {
    type Target = PieceDetails;

    fn deref(&self) -> &PieceDetails {
        &self.details
    }
}

impl std::ops::DerefMut for PieceRecord {
    fn deref_mut(&mut self) -> &mut PieceDetails {
        Arc::make_mut(&mut self.details)
    }
}

impl PieceRecord {
    pub(super) fn identity(&self) -> (&UnitKey, u32) {
        (&self.unit_key, self.piece_index)
    }

    pub(super) fn release_posted(&mut self) {
        static EMPTY: LazyLock<Arc<PieceDetails>> = LazyLock::new(Arc::default);
        static BUDGET: LazyLock<Arc<PieceDetails>> = LazyLock::new(|| {
            Arc::new(PieceDetails {
                local_retry: Some(LocalRetryMark::Budget),
                ..PieceDetails::default()
            })
        });
        match (&self.local_retry, &self.notice_origin, self.retry_at) {
            (None, None, None) if self.summary.is_none() => self.details = Arc::clone(&EMPTY),
            (Some(LocalRetryMark::Budget), None, None) if self.summary.is_none() => {
                self.details = Arc::clone(&BUDGET)
            }
            _ => {
                let details = Arc::make_mut(&mut self.details);
                details.prepared_at = DateTime::default();
                details.outcome_at = None;
                details.payload = String::new();
                details.tool_card_members = Vec::new();
                details.nonce = None;
            }
        }
    }

    pub(crate) fn has_nonblank_payload(&self) -> bool {
        self.posted_payload_nonblank || !self.payload.trim().is_empty()
    }

    pub(crate) fn has_thinking_label(&self) -> bool {
        self.posted_payload_thinking || self.payload.starts_with(THINKING_LABEL)
    }

    pub(crate) fn needs_origin(&self) -> bool {
        use crate::domain::intake_identity::MISSING_STAMP;
        self.unit_key.kind == UnitKind::Body
            && matches!(&self.outcome, Some(PieceOutcome::Unresolved(reason)) if reason.as_str() == MISSING_STAMP)
    }

    pub(in crate::services::tui_o) fn next_send(&self, serial: u64) -> Option<LocalRetryMark> {
        match (&self.local_retry, &self.outcome) {
            (Some(LocalRetryMark::Budget), Some(PieceOutcome::NotFound)) => {
                Some(LocalRetryMark::Attempt {
                    root_serial: serial,
                })
            }
            _ if self.needs_origin() => Some(LocalRetryMark::Attempt {
                root_serial: serial,
            }),
            (mark, Some(PieceOutcome::NotSent)) => mark.clone(),
            _ => None,
        }
    }

    pub(in crate::services::tui_o) fn retry_due(
        &self,
        delay: std::time::Duration,
    ) -> Option<DateTime<Utc>> {
        let due = self
            .outcome_at?
            .checked_add_signed(chrono::Duration::from_std(delay).ok()?)?;
        Some(self.retry_at.map_or(due, |at| at.max(due)))
    }
}

impl super::LedgerState {
    pub(in crate::services::tui_o) fn is_display(&self, key: &UnitKey) -> bool {
        (key.kind == UnitKind::Tool && !key.is_turn_summary())
            || (key.kind == UnitKind::Body
                && self
                    .latest_piece(key, 0)
                    .is_some_and(|(_, r)| r.has_thinking_label()))
    }

    pub(super) fn resolve(&mut self, serial: u64, outcome: PieceOutcome, at: DateTime<Utc>) {
        let Some(piece) = self.pieces.get_mut(&serial) else {
            return self.violate(format!("result for unprepared serial {serial}"));
        };
        if matches!(piece.outcome, Some(PieceOutcome::Posted(_))) {
            return self.violate(format!("serial {serial} has a result after Posted"));
        }
        if let PieceOutcome::Posted(_) = outcome {
            piece.posted_payload_nonblank = piece.has_nonblank_payload();
            piece.posted_payload_thinking = piece.has_thinking_label();
            piece.release_posted();
        } else {
            piece.outcome_at = Some(at);
        }
        piece.outcome = Some(outcome);
        self.index_resolved(serial);
        if self.open_serial == Some(serial) {
            self.open_serial = None;
        }
    }

    pub(crate) fn awaiting_origin(&self) -> bool {
        self.budget_roots(0)
            .any(|serial| self.piece(serial).is_some_and(PieceRecord::needs_origin))
    }

    pub(in crate::services::tui_o) fn retry_root(
        &self,
        serial: u64,
        delay: std::time::Duration,
    ) -> Option<(&PieceRecord, LocalRetryMark, DateTime<Utc>)> {
        let root = self.piece(serial)?;
        if self.excluded(&root.unit_key).is_some()
            || self.latest_piece(&root.unit_key, root.piece_index)?.0 != serial
        {
            return None;
        }
        let due = if root.needs_origin() {
            root.outcome_at?
        } else {
            root.retry_due(delay)?
        };
        Some((root, root.next_send(serial)?, due))
    }

    pub(in crate::services::tui_o) fn unsent_original(
        &self,
        key: &UnitKey,
        index: u32,
    ) -> Option<(u64, &PieceRecord)> {
        self.latest_piece(key, index).filter(|(serial, piece)| {
            piece.outcome == Some(PieceOutcome::NotSent)
                && self.unsent_originals.contains_key(serial)
        })
    }

    pub(in crate::services::tui_o) fn awaits_send(&self, serial: u64) -> bool {
        self.budget_roots.contains(&serial)
            || self.piece(serial).is_some_and(|piece| {
                self.unsent_original(&piece.unit_key, piece.piece_index)
                    .is_some_and(|(latest, _)| latest == serial)
            })
    }
}

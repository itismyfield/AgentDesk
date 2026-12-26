use chrono::{DateTime, Utc};

use super::input_notices::NoticeOrigin;
use super::{LocalRetryMark, PieceOutcome};
use crate::services::tui_o::shadow::{THINKING_LABEL, UnitKey};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceRecord {
    pub tool_card_members: Vec<String>,
    pub unit_key: UnitKey,
    pub piece_index: u32,
    pub payload: String,
    pub posted_payload_nonblank: bool,
    pub posted_payload_thinking: bool,
    pub anchor_id: u64,
    pub epoch: u64,
    pub prepared_at: DateTime<Utc>,
    pub outcome: Option<PieceOutcome>,
    pub nonce: Option<String>,
    pub local_retry: Option<LocalRetryMark>,
    pub notice_origin: Option<Box<NoticeOrigin>>,
    pub outcome_at: Option<DateTime<Utc>>,
    pub retry_at: Option<DateTime<Utc>>,
}

impl PieceRecord {
    pub(crate) fn has_nonblank_payload(&self) -> bool {
        self.posted_payload_nonblank || !self.payload.trim().is_empty()
    }

    pub(crate) fn has_thinking_label(&self) -> bool {
        self.posted_payload_thinking || self.payload.starts_with(THINKING_LABEL)
    }

    pub(crate) fn needs_origin(&self) -> bool {
        use crate::domain::intake_identity::MISSING_STAMP;
        self.unit_key.kind == crate::services::tui_o::shadow::UnitKind::Body
            && matches!(&self.outcome, Some(PieceOutcome::Unresolved(reason)) if reason == MISSING_STAMP)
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

    pub(in crate::services::tui_o::store) fn release_posted_payload(&mut self) {
        self.posted_payload_nonblank = self.has_nonblank_payload();
        self.posted_payload_thinking = self.has_thinking_label();
        self.payload = String::new();
    }
}

impl super::LedgerState {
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

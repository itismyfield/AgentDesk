use chrono::{DateTime, Utc};

use super::input_notices::NoticeOrigin;
use super::{LocalRetryMark, PieceOutcome};
use crate::services::tui_o::shadow::{THINKING_LABEL, UnitKey};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PieceRecord {
    pub tool_card_members: Vec<String>,
    pub unit_key: UnitKey,
    pub piece_index: u32,
    /// The writer ledger drops this allocation after Posted. Disk evidence retains the body.
    pub payload: String,
    /// Eligibility for re-post receipts survives release of a nonblank body.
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
}

impl PieceRecord {
    pub fn matches_posted_payload(&self, payload: &str, thinking_label: bool) -> bool {
        matches!(self.outcome, Some(PieceOutcome::Posted(id)) if id != 0)
            && (self.payload == payload
                || (thinking_label
                    && payload.strip_prefix(THINKING_LABEL) == Some(self.payload.as_str())))
    }

    pub(crate) fn has_nonblank_payload(&self) -> bool {
        self.posted_payload_nonblank || !self.payload.trim().is_empty()
    }

    pub(crate) fn has_thinking_label(&self) -> bool {
        self.posted_payload_thinking || self.payload.starts_with(THINKING_LABEL)
    }

    pub(in crate::services::tui_o::store) fn release_posted_payload(&mut self) {
        self.posted_payload_nonblank = self.has_nonblank_payload();
        self.posted_payload_thinking = self.has_thinking_label();
        self.payload = String::new();
    }
}

impl super::LedgerState {
    pub(in crate::services::tui_o) fn retry_root(
        &self,
        serial: u64,
        delay: std::time::Duration,
    ) -> Option<(&PieceRecord, DateTime<Utc>)> {
        let root = self.piece(serial)?;
        if self.excluded(&root.unit_key).is_some()
            || root.local_retry != Some(LocalRetryMark::Budget)
            || root.outcome != Some(PieceOutcome::NotFound)
            || self.latest_piece(&root.unit_key, root.piece_index)?.0 != serial
        {
            return None;
        }
        let due = root
            .outcome_at?
            .checked_add_signed(chrono::Duration::from_std(delay).ok()?)?;
        Some((root, due))
    }
}

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Utc};

use super::{LedgerEntry, LedgerLine, LedgerState, StoreError};

impl LedgerState {
    pub fn summary_hashes_for_test(&self) -> std::collections::BTreeSet<u64> {
        self.summary_text_and_piece_hashes().collect()
    }

    pub fn starting_at_for_test(initial_anchor: u64) -> Self {
        Self::starting_at(initial_anchor)
    }

    pub fn apply_for_test(&mut self, at: DateTime<Utc>, entry: LedgerEntry) {
        self.apply(at, entry);
    }

    pub(in crate::services::tui_o) fn card_tool_keys(
        &self,
    ) -> std::collections::BTreeSet<super::UnitKey> {
        self.card_snapshot()
            .iter()
            .flat_map(|(&scope, calls)| {
                calls
                    .iter()
                    .filter(|(key, excluded)| *excluded && key.is_tool_name())
                    .map(move |(key, _)| key.unit(scope))
            })
            .collect()
    }

    pub fn excluded_count_for_test(&self) -> usize {
        self.excluded.keys().count()
    }

    pub fn notice_bytes_for_test(&self) -> usize {
        self.estimated_bytes().notices
    }
}

pub fn append_for_test(
    path: &Path,
    at: DateTime<Utc>,
    entry: &LedgerEntry,
) -> Result<(), StoreError> {
    super::append(path, at, entry)
}

pub fn recover_for_test(path: &Path, initial_anchor: u64) -> Result<LedgerState, StoreError> {
    super::recover(path, initial_anchor)
}

pub fn prepared_payloads_for_test(path: &Path) -> BTreeMap<u64, String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(
            |line| match serde_json::from_str::<LedgerLine>(line).unwrap().entry {
                LedgerEntry::Prepared {
                    serial, payload, ..
                } => Some((serial, payload)),
                _ => None,
            },
        )
        .collect()
}

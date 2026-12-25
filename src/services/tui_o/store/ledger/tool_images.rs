use std::collections::HashSet;

use super::LedgerState;
use crate::services::tui_o::shadow::{UnitKeyRef, UnitKind};

impl LedgerState {
    /// A result already committed by the writer may have been committed before uploads existed.
    pub(crate) fn tool_result_keys(&self) -> HashSet<String> {
        self.excluded
            .keys()
            .filter(|key| key.kind == UnitKind::ToolResult)
            .map(|key| key.native_key.to_owned())
            .collect()
    }

    pub(crate) fn unresolved_body(&self) -> Option<(u64, &super::PieceRecord)> {
        self.unresolved()
            .filter(|(_, piece)| piece.unit_key.kind != UnitKind::ToolImage)
    }

    /// Recognize both the current hash mark and the older per-turn image key.
    pub(crate) fn image_attempted(&self, sha256: &str) -> bool {
        self.excluded
            .keys()
            .chain(self.latest.keys().map(|(key, _)| UnitKeyRef::from(key)))
            .any(|key| {
                if key.kind != UnitKind::ToolImage {
                    return false;
                }
                let key = key.native_key;
                key.strip_prefix("image:") == Some(sha256)
                    || key
                        .strip_prefix("img:")
                        .and_then(|key| key.rsplit_once(':'))
                        .is_some_and(|(_, hash)| hash == sha256)
            })
    }
}

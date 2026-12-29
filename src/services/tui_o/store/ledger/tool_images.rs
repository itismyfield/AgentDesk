use super::LedgerState;
use crate::services::tui_o::shadow::{UnitKeyRef, UnitKind};

impl LedgerState {
    pub(crate) fn unresolved_body(&self) -> Option<(u64, &super::PieceRecord)> {
        self.unresolved()
            .filter(|(_, piece)| piece.unit_key.kind != UnitKind::ToolImage)
    }

    pub(crate) fn image_attempted(&self, sha256: &str) -> bool {
        self.excluded
            .text_entries()
            .map(|(key, _)| key)
            .chain(
                self.latest_pieces()
                    .map(|piece| UnitKeyRef::from(&piece.unit_key)),
            )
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

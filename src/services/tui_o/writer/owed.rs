use super::pieces::Derived;
use crate::services::tui_o::shadow::{UnitKey, UnitKind};
use crate::services::tui_o::store::ledger::{LedgerState, PieceOutcome};

pub(super) fn card_key(derived: &Derived) -> Option<&UnitKey> {
    let Derived::Piece(piece) = derived else {
        return None;
    };
    piece.unit_key.card_last_member()?;
    Some(&piece.unit_key)
}

pub(super) fn acked(ledger: &LedgerState, derived: &Derived) -> bool {
    match derived {
        Derived::Piece(piece)
            if piece.unit_key.kind == UnitKind::InputNotice && piece.index == 0 =>
        {
            ledger.input_notice_settled(&piece.unit_key)
        }
        Derived::Piece(piece) | Derived::Image(piece, _) => {
            let latest = ledger.latest_piece(&piece.unit_key, piece.index);
            let posted =
                latest.is_some_and(|(_, p)| matches!(p.outcome, Some(PieceOutcome::Posted(_))));
            posted || ledger.excluded(&piece.unit_key).is_some()
        }
        Derived::Excluded { unit_key, .. } => ledger.excluded(unit_key).is_some(),
        Derived::Blocked { .. } | Derived::SkipResumeChrome { .. } => false,
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod test_support;

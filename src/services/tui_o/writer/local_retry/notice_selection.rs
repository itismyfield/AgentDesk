//! Selects independent notice retries without putting their debt in the Body barrier.

use super::super::pieces::PieceWork;
use super::{LedgerState, Pending};
use crate::services::tui_o::shadow::UnitKind;

pub(super) fn is_notice(piece: &PieceWork) -> bool {
    piece.unit_key.kind == UnitKind::InputNotice
}

pub(super) fn after_first<'a>(
    ledger: &'a LedgerState,
    first: Option<&Pending>,
) -> impl Iterator<Item = Pending> + 'a {
    let from = first.map_or(ledger.next_serial(), |root| {
        root.root_serial.saturating_add(1)
    });
    ledger
        .budget_roots(from)
        .filter_map(move |serial| super::pending_at(ledger, serial))
}

pub(super) fn for_notice(ledger: &LedgerState, piece: &PieceWork) -> Option<Pending> {
    let (serial, _) = ledger.latest_piece(&piece.unit_key, piece.index)?;
    super::pending_at(ledger, serial)
}

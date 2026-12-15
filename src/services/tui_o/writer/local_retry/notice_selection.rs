//! Selects independent notice retries without putting their debt in the Body barrier.

use super::super::pieces::PieceWork;
use super::{LedgerState, LocalRetryMark, Pending};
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

pub(super) fn for_notice(
    ledger: &LedgerState,
    piece: &PieceWork,
    mark: Option<&LocalRetryMark>,
) -> Option<Pending> {
    let serial = match mark {
        Some(LocalRetryMark::Attempt { root_serial }) => *root_serial,
        _ => ledger.latest_piece(&piece.unit_key, piece.index)?.0,
    };
    super::pending_at(ledger, serial)
}

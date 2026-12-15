//! Selects independent notice retries without putting their debt in the Body barrier.

use chrono::{DateTime, Utc};

use super::super::{pieces::PieceWork, reply_anchor::ReplyRef};
use super::{LOCAL_RETRY_DELAY, LedgerState, LocalRetryMark, Pending};
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::store::ledger::{PieceOutcome, PieceRecord};

pub(super) fn is_notice(piece: &PieceWork) -> bool {
    piece.unit_key.kind == UnitKind::InputNotice
}

pub(super) fn root_at(ledger: &LedgerState, serial: u64) -> Option<(&PieceRecord, DateTime<Utc>)> {
    let root = ledger.piece(serial)?;
    if ledger.excluded(&root.unit_key).is_some()
        || root.local_retry != Some(LocalRetryMark::Budget)
        || root.outcome != Some(PieceOutcome::NotFound)
        || ledger.latest_piece(&root.unit_key, root.piece_index)?.0 != serial
    {
        return None;
    }
    let due = root
        .outcome_at?
        .checked_add_signed(chrono::Duration::from_std(LOCAL_RETRY_DELAY).ok()?)?;
    Some((root, due))
}

pub(super) fn at(ledger: &LedgerState, serial: u64) -> Option<Pending> {
    let (root, due) = root_at(ledger, serial)?;
    Some(Pending {
        root_serial: serial,
        piece: PieceWork {
            tool_card_members: root.tool_card_members.clone(),
            output_origin: ledger.output_origin(serial).cloned(),
            unit_key: root.unit_key.clone(),
            index: root.piece_index,
            payload: root.payload.clone(),
            notice_origin: root.notice_origin.clone(),
            reply: ledger.reply_to(serial).map(ReplyRef::Fixed),
        },
        due,
    })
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
        .filter_map(move |serial| at(ledger, serial))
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
    at(ledger, serial)
}

//! A single retry derived entirely from the existing ledger, including its saved payload and time.

use std::time::Duration;

use chrono::{DateTime, Utc};

use super::deliver::{ChannelWriter, Step};
use super::pieces::PieceWork;
use super::{AlarmSink, DeliveryLease, DiscordPort};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::{LedgerState, LocalRetryMark, PieceOutcome};

mod notice_selection;

pub const LOCAL_RETRY_DELAY: Duration = Duration::from_secs(30);

pub struct Pending {
    pub root_serial: u64,
    pub piece: PieceWork,
    pub due: DateTime<Utc>,
}

pub fn pending(ledger: &LedgerState) -> Option<Pending> {
    ledger.budget_roots(0).find_map(|serial| {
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
        Some(Pending {
            root_serial: serial,
            piece: PieceWork {
                tool_card_members: root.tool_card_members.clone(),
                output_origin: ledger.output_origin(serial).cloned(),
                unit_key: root.unit_key.clone(),
                index: root.piece_index,
                payload: root.payload.clone(),
                notice_origin: root.notice_origin.clone(),
                reply: ledger
                    .reply_to(serial)
                    .map(super::reply_anchor::ReplyRef::Fixed),
            },
            due,
        })
    })
}

/// Shared by one publishing poll. A ledger write invalidates both retry selections.
#[derive(Default)]
pub(super) struct RetryCycle {
    selection: Option<(u64, Selection)>,
}

struct Selection {
    first: Option<Pending>,
    body: Option<Option<Pending>>,
}

impl Selection {
    fn new(ledger: &LedgerState) -> Self {
        Self {
            first: pending(ledger),
            body: None,
        }
    }

    fn body(&mut self, ledger: &LedgerState) -> Option<&Pending> {
        if let Some(first) = &self.first
            && !notice_selection::is_notice(&first.piece)
        {
            return Some(first);
        }
        self.body
            .get_or_insert_with(|| {
                notice_selection::after_first(ledger, self.first.as_ref())
                    .find(|root| !notice_selection::is_notice(&root.piece))
            })
            .as_ref()
    }
}

fn with_selection<T>(
    store: &ChannelStore,
    cycle: Option<&mut RetryCycle>,
    read: impl FnOnce(&mut Selection, &LedgerState) -> T,
) -> T {
    let ledger = store.ledger();
    let Some(cycle) = cycle else {
        return read(&mut Selection::new(ledger), ledger);
    };
    let revision = store.ledger_revision();
    if cycle
        .selection
        .as_ref()
        .is_some_and(|(cached, _)| *cached != revision)
    {
        cycle.selection = None;
    }
    let (_, selection) = cycle
        .selection
        .get_or_insert_with(|| (revision, Selection::new(ledger)));
    read(selection, ledger)
}

/// Recheck against the current ledger revision under the ownership gate after taking the lease.
pub(super) fn may_prepare(
    store: &ChannelStore,
    cycle: Option<&mut RetryCycle>,
    piece: &PieceWork,
    mark: Option<&LocalRetryMark>,
) -> bool {
    let check = |root: Option<&Pending>| match (mark, root) {
        (Some(LocalRetryMark::Attempt { root_serial }), Some(candidate)) => {
            *root_serial == candidate.root_serial && candidate.piece == *piece
        }
        (Some(LocalRetryMark::Attempt { .. }), None) | (_, Some(_)) => false,
        (_, None) => true,
    };
    if notice_selection::is_notice(piece) {
        return check(notice_selection::for_notice(store.ledger(), piece, mark).as_ref());
    }
    with_selection(store, cycle, |selection, ledger| {
        check(selection.body(ledger))
    })
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn has_local_retry_for_test(&mut self) -> bool {
        self.has_local_retry()
    }

    pub(crate) fn has_local_retry(&mut self) -> bool {
        let (store, cycle) = self.retry_state();
        with_selection(store, cycle, |selection, ledger| {
            selection.body(ledger).is_some()
        })
    }

    pub(super) fn has_local_tool_card_retry(&mut self) -> bool {
        let (store, cycle) = self.retry_state();
        with_selection(store, cycle, |selection, ledger| {
            selection
                .body(ledger)
                .is_some_and(|pending| !pending.piece.tool_card_members.is_empty())
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn retry_local_for_test(&mut self, now: DateTime<Utc>) -> Step {
        self.retry_local(now).await
    }

    pub(crate) async fn retry_local(&mut self, now: DateTime<Utc>) -> Step {
        if self.is_stopped() {
            return Step::Stopped;
        }
        // Unmarked restores keep their existing actor settlement path.
        let settle = self
            .store()
            .ledger()
            .unresolved()
            .is_some_and(|(_, record)| record.local_retry.is_some());
        if settle && let Err(step) = self.settle_open().await {
            return step;
        }
        let (store, cycle) = self.retry_state();
        let candidates: Vec<_> = with_selection(store, cycle, |selection, ledger| {
            let first = selection.first.as_ref();
            first
                .iter()
                .map(|root| root.root_serial)
                .chain(notice_selection::after_first(ledger, first).map(|root| root.root_serial))
                .collect()
        });
        for serial in candidates {
            let Some(root) = notice_selection::at(self.store().ledger(), serial) else {
                continue;
            };
            let notice = notice_selection::is_notice(&root.piece);
            if let Some(step) = self.exclude_tool_result(&root.piece.unit_key) {
                return step;
            }
            if now < root.due {
                if notice {
                    continue;
                }
                return Step::LeaseBusy;
            }
            let mark = LocalRetryMark::Attempt {
                root_serial: root.root_serial,
            };
            let step = self.send_piece(&root.piece, None, Some(mark), None).await;
            if notice && matches!(step, Step::Withheld | Step::LeaseBusy) {
                continue;
            }
            return step;
        }
        Step::Done
    }
}

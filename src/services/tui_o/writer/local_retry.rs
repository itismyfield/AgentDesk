//! A single retry derived entirely from the existing ledger, including its saved payload and time.

use std::time::Duration;

use chrono::{DateTime, Utc};

use super::deliver::{ChannelWriter, Step};
use super::pieces::PieceWork;
use super::reply_anchor::ReplyRef;
use super::turn_summary::TURN_SUMMARY_SUFFIX;
use super::{AlarmSink, DeliveryLease, DiscordPort};
use crate::services::tui_o::shadow::{THINKING_LABEL, UnitKind};
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::{LedgerState, LocalRetryMark};

mod notice_selection;

pub const LOCAL_RETRY_DELAY: Duration = Duration::from_secs(30);

pub struct Pending {
    pub root_serial: u64,
    pub piece: PieceWork,
    pub due: DateTime<Utc>,
}

pub fn pending(ledger: &LedgerState) -> Option<Pending> {
    ledger
        .budget_roots(0)
        .find_map(|serial| pending_at(ledger, serial))
}

fn pending_at(ledger: &LedgerState, serial: u64) -> Option<Pending> {
    let (root, due) = ledger.retry_root(serial, LOCAL_RETRY_DELAY)?;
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
        let ledger = self.store().ledger();
        ledger
            .budget_roots(0)
            .filter_map(|serial| ledger.retry_root(serial, LOCAL_RETRY_DELAY))
            .any(|(root, _)| root.unit_key.card_last_member().is_some())
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn retry_local_for_test(&mut self, now: DateTime<Utc>) -> Step {
        self.retry_local(now).await
    }

    pub(crate) async fn retry_local(&mut self, now: DateTime<Utc>) -> Step {
        self.retry_local_with_boot_hold(now, false).await
    }

    pub(crate) async fn retry_local_with_boot_hold(
        &mut self,
        now: DateTime<Utc>,
        hold_progress: bool,
    ) -> Step {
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
            let Some(root) = pending_at(self.store().ledger(), serial) else {
                continue;
            };
            let notice = notice_selection::is_notice(&root.piece);
            if let Some(step) = self.exclude_tool_result(&root.piece.unit_key) {
                return step;
            }
            if self
                .stale_backlog
                .as_ref()
                .is_some_and(|boot| boot.is_stale_retry(&root.piece))
            {
                return self.record_stale_piece(&root.piece, None);
            }
            if now < root.due
                || (hold_progress
                    && !notice
                    && is_boot_progress_root(self.store().ledger(), &root.piece))
            {
                if notice {
                    continue;
                }
                return Step::LeaseBusy;
            }
            let mark = LocalRetryMark::Attempt {
                root_serial: root.root_serial,
            };
            let step = self
                .send_piece(&root.piece, None, Some(mark), None, None)
                .await;
            if notice && matches!(step, Step::Withheld | Step::LeaseBusy) {
                continue;
            }
            return step;
        }
        Step::Done
    }
}

fn is_boot_progress_root(ledger: &LedgerState, piece: &PieceWork) -> bool {
    let key = &piece.unit_key;
    key.card_last_member().is_some()
        || (key.kind == UnitKind::Tool && key.native_key.ends_with(TURN_SUMMARY_SUFFIX))
        || (key.kind == UnitKind::Body
            && ledger
                .latest_piece(key, 0)
                .is_some_and(|(_, record)| record.payload.starts_with(THINKING_LABEL)))
}

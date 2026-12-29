use std::time::Duration;

use chrono::{DateTime, Utc};

use super::deliver::{ChannelWriter, Step};
use super::pieces::PieceWork;
use super::reply_anchor::ReplyRef;
use super::{AlarmSink, DeliveryLease, DiscordPort};
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::store::ChannelStore;
use crate::services::tui_o::store::ledger::{LedgerState, LocalRetryMark};

pub const LOCAL_RETRY_DELAY: Duration = Duration::from_secs(30);

pub struct Pending {
    pub root_serial: u64,
    pub piece: PieceWork,
    pub mark: LocalRetryMark,
    pub due: DateTime<Utc>,
}

pub fn pending(ledger: &LedgerState) -> Option<Pending> {
    pending_roots(ledger).next()
}

fn pending_roots(ledger: &LedgerState) -> impl Iterator<Item = Pending> + '_ {
    ledger
        .budget_roots(0)
        .filter_map(|serial| pending_at(ledger, serial))
}

fn pending_at(ledger: &LedgerState, serial: u64) -> Option<Pending> {
    let (root, mark, due) = ledger.retry_root(serial, LOCAL_RETRY_DELAY)?;
    Some(Pending {
        root_serial: serial,
        piece: PieceWork {
            tool_card_members: root.tool_card_members.clone(),
            unit_key: root.unit_key.clone(),
            index: root.piece_index,
            payload: root.payload.clone(),
            summary: root.summary,
            notice_origin: root.notice_origin.clone(),
            reply: ledger.reply_to(serial).map(ReplyRef::Fixed),
        },
        mark,
        due,
    })
}

#[derive(Default)]
pub(super) struct RetryCycle {
    revision: Option<u64>,
    body: Option<Pending>,
}

impl RetryCycle {
    fn body(&mut self, store: &ChannelStore) -> Option<&Pending> {
        let revision = store.ledger_revision();
        if self.revision != Some(revision) {
            self.body = pending_roots(store.ledger())
                .find(|root| root.piece.unit_key.kind != UnitKind::InputNotice);
            self.revision = Some(revision);
        }
        self.body.as_ref()
    }
}

pub(super) fn may_prepare(
    store: &ChannelStore,
    cycle: Option<&mut RetryCycle>,
    piece: &PieceWork,
    mark: Option<&LocalRetryMark>,
) -> bool {
    let check = |root: Option<&Pending>| match (mark, root) {
        (Some(mark), Some(candidate)) => *mark == candidate.mark && candidate.piece == *piece,
        (Some(LocalRetryMark::Attempt { .. }), None) | (_, Some(_)) => false,
        (_, None) => true,
    };
    if piece.unit_key.kind == UnitKind::InputNotice {
        let ledger = store.ledger();
        let pending = ledger
            .latest_piece(&piece.unit_key, piece.index)
            .and_then(|(serial, _)| pending_at(ledger, serial));
        return check(pending.as_ref());
    }
    check(cycle.unwrap_or(&mut RetryCycle::default()).body(store))
}

impl<P: DiscordPort, L: DeliveryLease, A: AlarmSink> ChannelWriter<P, L, A> {
    #[cfg(any(test, feature = "test-support"))]
    pub fn has_local_retry_for_test(&mut self) -> bool {
        self.has_local_retry()
    }

    pub(crate) fn has_local_retry(&mut self) -> bool {
        let (store, cycle) = self.retry_state();
        cycle
            .unwrap_or(&mut RetryCycle::default())
            .body(store)
            .is_some()
    }

    pub(super) fn has_local_tool_card_retry(&mut self) -> bool {
        let ledger = self.store().ledger();
        ledger
            .budget_roots(0)
            .filter_map(|serial| ledger.retry_root(serial, LOCAL_RETRY_DELAY))
            .any(|(root, _, _)| root.unit_key.card_last_member().is_some())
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
        let settle = self
            .store()
            .ledger()
            .unresolved()
            .is_some_and(|(_, record)| record.local_retry.is_some());
        if settle && let Err(step) = self.settle_open().await {
            return step;
        }
        let ledger = self.store().ledger();
        let candidates: Vec<_> = ledger
            .budget_roots(0)
            .filter(|&serial| ledger.retry_root(serial, LOCAL_RETRY_DELAY).is_some())
            .collect();
        for serial in candidates {
            let Some(root) = pending_at(self.store().ledger(), serial) else {
                continue;
            };
            let notice = root.piece.unit_key.kind == UnitKind::InputNotice;
            if let Some(step) = self.exclude_tool_result(&root.piece.unit_key) {
                return step;
            }
            if self
                .stale_backlog
                .as_ref()
                .is_some_and(|boot| boot.is_stale_retry(&root.piece))
            {
                return self.record_stale(&root.piece.unit_key, None);
            }
            if now < root.due
                || self.undecided.contains(&root.piece.unit_key)
                || (hold_progress
                    && !notice
                    && is_boot_progress_root(self.store().ledger(), &root.piece))
            {
                if notice {
                    continue;
                }
                return Step::LeaseBusy;
            }
            let step = self
                .send_piece(&root.piece, Some(root.mark), None, None)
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
        || (key.kind == UnitKind::Body
            && ledger
                .latest_piece(key, 0)
                .is_some_and(|(_, record)| record.has_thinking_label()))
}

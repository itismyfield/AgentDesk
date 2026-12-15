//! Retained replay drops only durable acknowledgements after all derivation has finished.

use super::pieces::Derived;
use crate::services::tui_o::shadow::UnitKind;
use crate::services::tui_o::store::ledger::{LedgerState, PieceOutcome};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReplaySummary {
    pub before: usize,
    pub posted: usize,
    pub excluded: usize,
    pub kept: usize,
    pub deferred: bool,
    #[cfg(any(test, feature = "test-support"))]
    pub order_links_checked: usize,
}

pub(super) fn filter(
    ledger: &LedgerState,
    retain: impl FnOnce(&mut dyn FnMut(&Derived) -> bool),
) -> ReplaySummary {
    #[cfg(any(test, feature = "test-support"))]
    let mut kept = Vec::new();
    let mut summary = ReplaySummary {
        deferred: ledger.unresolved_body().is_some() || ledger.violation().is_some(),
        ..ReplaySummary::default()
    };
    retain(&mut |derived| {
        summary.before += 1;
        let acked = !summary.deferred && acked(ledger, derived);
        if !acked {
            summary.kept += 1;
            #[cfg(any(test, feature = "test-support"))]
            SNAPSHOTS.with_borrow(|snapshots| {
                if snapshots.is_some() {
                    kept.push(derived.clone());
                }
            });
            return true;
        }
        let posted = match derived {
            Derived::Piece(piece) | Derived::Image(piece, _)
                if ledger.excluded(&piece.unit_key).is_none() =>
            {
                ledger
                    .latest_piece(&piece.unit_key, piece.index)
                    .is_some_and(|(_, p)| matches!(p.outcome, Some(PieceOutcome::Posted(_))))
            }
            _ => false,
        };
        if posted {
            summary.posted += 1;
        } else {
            summary.excluded += 1;
        }
        false
    });
    #[cfg(any(test, feature = "test-support"))]
    SNAPSHOTS.with_borrow_mut(|snapshots| {
        if let Some(snapshots) = snapshots {
            snapshots.push((summary, kept));
        }
    });
    summary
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
        Derived::Blocked { .. } => false,
    }
}

pub(super) fn independent_hole(item: &Derived) -> bool {
    match item {
        Derived::Piece(piece) => match piece.unit_key.kind {
            UnitKind::Body => {
                !piece.unit_key.native_key.ends_with("#safety_classifier")
                    && !piece.unit_key.native_key.starts_with("omit:")
            }
            UnitKind::InputNotice => piece.notice_origin.is_some(),
            _ => false,
        },
        Derived::Image(_, _) => true,
        _ => false,
    }
}

pub fn after_open(pending: &mut bool, ledger: &LedgerState) -> bool {
    if !*pending || ledger.unresolved_body().is_some() || ledger.violation().is_some() {
        return false;
    }
    *pending = false;
    true
}

pub(super) struct Budget {
    steps: usize,
    started: std::time::Instant,
}

impl Budget {
    pub(super) fn new() -> Self {
        Self {
            steps: 0,
            started: std::time::Instant::now(),
        }
    }

    pub(super) async fn yield_if_due(&mut self) {
        self.steps += 1;
        if self.steps >= 64 || self.started.elapsed() >= std::time::Duration::from_millis(10) {
            tokio::task::yield_now().await;
            self.steps = 0;
            self.started = std::time::Instant::now();
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
type Snapshot = (ReplaySummary, Vec<Derived>);

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static SNAPSHOTS: std::cell::RefCell<Option<Vec<Snapshot>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn capture() {
    SNAPSHOTS.with_borrow_mut(|snapshots| *snapshots = Some(Vec::new()));
}

#[cfg(any(test, feature = "test-support"))]
pub fn snapshots() -> Vec<Snapshot> {
    SNAPSHOTS.with_borrow(|snapshots| snapshots.clone().unwrap_or_default())
}

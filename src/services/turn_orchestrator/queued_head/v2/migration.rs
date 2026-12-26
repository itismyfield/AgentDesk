use super::*;
use crate::services::turn_orchestrator::queued_head::SnapshotMeta;

pub(super) const UNANCHORED: u64 = u64::MAX;

pub(super) fn legacy(items: Vec<PendingQueueItem>, meta: Option<Box<SnapshotMeta>>) -> SnapshotV2 {
    let head = meta
        .as_ref()
        .and_then(|meta| meta.head_injection.as_ref())
        .filter(|head| head.phase != HeadPhase::Reserved)
        .map(|head| InputAttempt {
            identity: head.identity.clone(),
            original: items
                .first()
                .cloned()
                .unwrap_or_else(|| head.original.clone()),
            phase: HeadPhase::Unknown,
            attempt: None,
            payload: None,
            confirmation_deadline_ms: None,
            resolved_source: None,
            payload_window: None,
            routine_delivery: None,
            resolved_target: None,
            preparation_hold: None,
            legacy_attempt: head.attempt.clone(),
        });
    SnapshotV2 {
        version: 2,
        items,
        head_injection: head,
        closed: Closed(
            meta.map(|meta| {
                meta.terminal_identities
                    .into_iter()
                    .map(|identity| TerminalIdentity {
                        identity,
                        settled_at_ms: UNANCHORED,
                        native_attempt: None,
                    })
                    .map(ClosedEntry::Terminal)
                    .collect()
            })
            .unwrap_or_default(),
        ),
        ..Default::default()
    }
}

pub(super) fn anchor_terminals(snapshot: &mut SnapshotV2, now: u64) {
    for terminal in snapshot.closed.terminals_mut() {
        if terminal.settled_at_ms == UNANCHORED {
            terminal.settled_at_ms = now;
        }
    }
}

#[cfg(test)]
#[path = "migration_tests.rs"]
mod tests;

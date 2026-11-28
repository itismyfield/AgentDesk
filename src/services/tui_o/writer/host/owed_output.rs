use super::{GatewayOwnership, OwnershipGate, Readiness, Undelivered, locked};
use crate::services::session_host::{NativeEnd, OwedKind, OwedOutput, OwedOutputRead};
use crate::services::tui_o::store::OStore;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn execution_gate(readiness: &Readiness, channel: u64) -> Option<Arc<OwnershipGate>> {
    let live = locked(&readiness.live);
    let live = live.get(&channel)?;
    (!*live.stopping.borrow() && live.stopping.has_changed().is_ok()).then(|| live.gate.clone())
}

impl Readiness {
    /// Prepare a fresh read of this owner generation without polling the actor yet.
    pub fn owed_output_read<'a>(
        &'a self,
        channel: u64,
        generation: i64,
        runtime_root: &'a Path,
        native_end: NativeEnd,
        limit: Duration,
    ) -> OwedOutputRead<'a> {
        OwedOutputRead {
            read: Box::pin(read(
                self,
                channel,
                generation,
                runtime_root,
                native_end,
                limit,
            )),
        }
    }
}

async fn read(
    readiness: &Readiness,
    channel: u64,
    generation: i64,
    runtime_root: &Path,
    native_end: NativeEnd,
    limit: Duration,
) -> OwedOutput {
    let Some(writer) = readiness.hosted_by(channel) else {
        return if matches!(OStore::read_init_at(runtime_root, channel), Ok(None))
            && readiness.hosted_by(channel).is_none()
        {
            OwedOutput::Zero
        } else {
            OwedOutput::Unknown
        };
    };
    let Some(gate) = execution_gate(readiness, channel) else {
        return OwedOutput::Unknown;
    };
    let ownership = gate.current();
    if !matches!(ownership, GatewayOwnership::ExecutionOwned { generation: current, .. } if current == generation)
    {
        return OwedOutput::Unknown;
    }
    let Some(poll) = readiness.undelivered_after(channel, limit).await else {
        return OwedOutput::Unknown;
    };
    if readiness.hosted_by(channel) != Some(writer)
        || execution_gate(readiness, channel).is_none_or(|current| !Arc::ptr_eq(&current, &gate))
        || gate.current() != ownership
    {
        return OwedOutput::Unknown;
    }
    classify(&poll, native_end)
}

fn classify(poll: &Undelivered, native: NativeEnd) -> OwedOutput {
    let terminal = poll.unsealed > 0 && native == NativeEnd::Ended;
    let kinds: Vec<_> = [
        (OwedKind::Owed, poll.owed),
        (OwedKind::NoticeOwed, poll.notice_owed),
        (OwedKind::Prepared, poll.prepared),
        (OwedKind::Unsealed, if terminal { 0 } else { poll.unsealed }),
        (OwedKind::Uncaptured, poll.uncaptured),
        (OwedKind::BindingPending, poll.binding_pending),
        (OwedKind::VerifiedWork, poll.verified_work),
        (OwedKind::Posting, poll.posting),
    ]
    .into_iter()
    .filter_map(|(kind, count)| (count != 0).then_some(kind))
    .collect();
    if !kinds.is_empty() {
        OwedOutput::Draining(kinds)
    } else if terminal {
        OwedOutput::Terminal
    } else {
        OwedOutput::Zero
    }
}

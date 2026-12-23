//! #4260: the intervention-queue capacity-overflow eviction primitive, split
//! out of the giant `turn_orchestrator` root. Capacity eviction (drop-oldest
//! when the queue exceeds `MAX_INTERVENTIONS_PER_CHANNEL`) is the genuine
//! input-loss vector (silent-loss vector 2), so it emits the dedicated
//! `QueueExitKind::Overflow` — the only kind the sink
//! (`apply_queue_exit_feedback`) dead-letters + notifies on. Benign producers
//! (Clear full drain, active-source purge) keep `Superseded` and are never
//! dead-lettered. Every head-drain site routes through here so a capacity evict
//! always produces exit events — never a bare `queue.drain(..)`.

use super::{Intervention, MAX_INTERVENTIONS_PER_CHANNEL, QueueExitEvent, QueueExitKind};

/// Drain the oldest `queue.len() - MAX` entries as `Overflow` exit events.
pub(super) fn drain_head_overflow(queue: &mut Vec<Intervention>) -> Vec<QueueExitEvent> {
    drain_head_overflow_behind(queue, false)
}

/// A reserved head keeps its payload; overflow evicts the oldest unprotected tail.
pub(super) fn drain_head_overflow_behind(
    queue: &mut Vec<Intervention>,
    reserved_front: bool,
) -> Vec<QueueExitEvent> {
    if queue.len() <= MAX_INTERVENTIONS_PER_CHANNEL {
        return Vec::new();
    }
    let overflow = queue.len() - MAX_INTERVENTIONS_PER_CHANNEL;
    let first = usize::from(reserved_front);
    queue
        .drain(first..first + overflow)
        .map(|intervention| QueueExitEvent::new(intervention, QueueExitKind::Overflow))
        .collect()
}

#[cfg(test)]
#[path = "overflow_s2b_tests.rs"]
mod s2b_tests;

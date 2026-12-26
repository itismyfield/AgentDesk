use super::{Intervention, MAX_INTERVENTIONS_PER_CHANNEL, QueueExitEvent, QueueExitKind};

pub(super) fn drain_head_overflow(queue: &mut Vec<Intervention>) -> Vec<QueueExitEvent> {
    drain_head_overflow_behind(queue, false)
}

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

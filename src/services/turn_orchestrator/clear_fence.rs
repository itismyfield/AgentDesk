//! Exact inputs discarded by a clear stay refused across actor reincarnations.
use std::sync::Arc;

use super::{ChannelMailboxState, Intervention, remint_fence::FenceCell};
use poise::serenity_prelude::MessageId;

pub(super) type Released = Box<dyn FnOnce(std::sync::Weak<DispatchLease>) + Send + Sync>;

#[derive(Default)]
pub struct DispatchLease {
    fence: Option<FenceCell>,
    sources: Vec<MessageId>,
    released: Option<Box<dyn FnOnce() + Send + Sync>>,
}
impl std::fmt::Debug for DispatchLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DispatchLease")
            .field("sources", &self.sources)
            .finish_non_exhaustive()
    }
}
impl Drop for DispatchLease {
    fn drop(&mut self) {
        if let Some(released) = self.released.take() {
            released();
        }
    }
}

impl DispatchLease {
    pub(super) fn new(fence: FenceCell, sources: Vec<MessageId>, on_drop: Released) -> Arc<Self> {
        Arc::new_cyclic(|lease: &std::sync::Weak<Self>| Self {
            released: Some(Box::new({
                let lease = lease.clone();
                move || on_drop(lease)
            })),
            fence: Some(fence),
            sources,
        })
    }

    pub fn superseded_by_clear(&self) -> bool {
        self.fence
            .as_ref()
            .is_some_and(|fence| fence.refuses_discarded(&self.sources))
    }
}

pub(super) fn refuses(state: &ChannelMailboxState, item: &Intervention) -> bool {
    let sources: Vec<_> = item
        .source_message_ids
        .iter()
        .copied()
        .chain([item.message_id])
        .collect();
    state.remint_fence.refuses_discarded(&sources)
}

#[cfg(test)]
#[path = "clear_fence/clear_fence_tests.rs"]
mod tests;

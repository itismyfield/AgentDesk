//! Exact inputs discarded by a clear stay refused across actor reincarnations.
use std::sync::{Arc, Weak};

use super::{ChannelMailboxState, Intervention, remint_fence::FenceCell};
use poise::serenity_prelude::MessageId;

#[derive(Default)]
pub struct DispatchLease {
    fence: Option<FenceCell>,
    sources: Vec<MessageId>,
    released: Option<super::DispatchReleased>,
    identity: Weak<Self>,
}

impl DispatchLease {
    pub(super) fn new(
        fence: FenceCell,
        sources: Vec<MessageId>,
        released: super::DispatchReleased,
    ) -> Arc<Self> {
        Arc::new_cyclic(|identity| Self {
            fence: Some(fence),
            sources,
            released: Some(released),
            identity: identity.clone(),
        })
    }

    pub fn superseded_by_clear(&self) -> bool {
        self.fence
            .as_ref()
            .is_some_and(|fence| fence.refuses_discarded(&self.sources))
    }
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
            released(self.identity.clone());
        }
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

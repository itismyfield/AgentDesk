use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use super::{ExecutionFence, TerminationFence, execution_fences};

fn any_fence(nonce: &str, judge: impl Fn(&ExecutionFence) -> bool) -> bool {
    let fences: Vec<_> = execution_fences()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|((.., execution), _)| execution == nonce)
        .map(|(_, fence)| fence.clone())
        .collect();
    fences.iter().any(|fence| judge(fence))
}

pub fn execution_closing(nonce: &str) -> bool {
    any_fence(nonce, |fence| {
        fence.state.lock().unwrap_or_else(PoisonError::into_inner).1
    })
}

pub fn execution_detached(nonce: &str) -> bool {
    any_fence(nonce, |fence| fence.detached.load(Ordering::Acquire))
}

impl TerminationFence {
    pub fn detach(self) {
        self.0.fence.detached.store(true, Ordering::Release);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn shut_execution_for_test(nonce: &str) {
    let key = |part: &str| part.to_string();
    let fence = super::fence_at((
        key("node"),
        key("key"),
        key("socket"),
        key("session"),
        key("pane"),
        key(nonce),
    ));
    fence.state.lock().unwrap_or_else(PoisonError::into_inner).1 = true;
}

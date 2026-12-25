use super::CancelToken;
use std::sync::Arc;

impl crate::services::process::reaping::ReapingChild {
    pub fn track_cancel_token(&mut self, token: Option<&Arc<CancelToken>>) {
        self.track_reap(token.map(|token| {
            let generation = token.child_reap_generation();
            let token = Arc::downgrade(token);
            move |child: &mut std::process::Child| match token.upgrade() {
                Some(token) => token.try_reap_child(child, generation),
                None => child.try_wait(),
            }
        }));
    }
}

use super::*;

#[cfg(unix)]
pub(in crate::services::discord) async fn settle_claude_session_rotations(
    shared: &Arc<SharedData>,
) {
    for rotation in crate::services::tui_prompt_dedupe::pending_claude_session_rotations() {
        follow_hosted_rotation_selector(shared, &rotation).await;
    }
}

#[cfg(unix)]
#[path = "session_rotation_settle/selector.rs"]
mod selector;
#[cfg(unix)]
use selector::follow_hosted_rotation_selector;
#[cfg(unix)]
pub(in crate::services::discord) use selector::follow_pending_rotation_selector;

#[cfg(all(test, unix))]
#[path = "session_rotation_settle/selector_tests.rs"]
mod selector_tests;

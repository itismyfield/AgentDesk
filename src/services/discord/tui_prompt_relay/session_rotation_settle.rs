use super::*;

#[cfg(unix)]
pub(in crate::services::discord) async fn settle_claude_session_rotations(
    shared: &Arc<SharedData>,
) {
    for rotation in crate::services::tui_prompt_dedupe::pending_claude_session_rotations() {
        follow_hosted_rotation_selector(shared, &rotation).await;
    }
}

use super::super::recovery_engine::rotation_selector::follow_hosted_rotation_selector;

#[cfg(all(test, unix))]
#[path = "session_rotation_settle/selector_tests.rs"]
mod selector_tests;

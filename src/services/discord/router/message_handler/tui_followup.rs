#[path = "tui_followup/nameless_gate.rs"]
mod nameless_gate;
pub(in crate::services::discord) use nameless_gate::hosted_tui_promote_readiness_blocked;

use super::*;

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) static HOSTED_TUI_PROMOTE_BUSY_HOOK_FOR_TESTS: std::sync::Mutex<
    Option<bool>,
> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) struct HostedTuiPromoteBusyHookResetForTests;

#[cfg(any(test, feature = "test-support"))]
impl Drop for HostedTuiPromoteBusyHookResetForTests {
    fn drop(&mut self) {
        *HOSTED_TUI_PROMOTE_BUSY_HOOK_FOR_TESTS
            .lock()
            .expect("hosted tui promote busy hook lock") = None;
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) fn set_hosted_tui_promote_busy_for_tests(
    busy: bool,
) -> HostedTuiPromoteBusyHookResetForTests {
    *HOSTED_TUI_PROMOTE_BUSY_HOOK_FOR_TESTS
        .lock()
        .expect("hosted tui promote busy hook lock") = Some(busy);
    HostedTuiPromoteBusyHookResetForTests
}

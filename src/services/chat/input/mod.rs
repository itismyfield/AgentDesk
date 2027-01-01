pub mod answer_style;
pub mod boot;
pub mod boot_native;
pub mod busy_queue;
pub mod busy_send;
pub mod delivery_sweep;
pub mod dispatch;
pub mod lost_notice;
pub mod queue_commit;
#[path = "../../discord/receive.rs"]
pub mod receive;
pub mod start;
#[cfg(unix)]
pub use crate::services::chat::input::busy_send::acp_steer::offer_seat;
#[cfg(any(test, feature = "test-support"))]
#[path = "../test_fixtures/input.rs"]
pub mod test_fixture;
pub use start::input_payload;
mod transition_wake;
pub mod turn_start;

#[cfg(any(test, feature = "test-support"))]
pub use super::queue::transport::IntakeDeps;
#[cfg(any(test, feature = "test-support"))]
pub use crate::services::chat::input::busy_send::test_support as busy_inject_support;
pub use crate::services::cluster::intake_turn::IntakeExecution;
pub use crate::services::cluster::intake_turn::TurnKind;
#[cfg(any(test, feature = "test-support"))]
pub use dispatch::abort_transient_watch_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use dispatch::boot_probe;
#[cfg(any(test, feature = "test-support"))]
pub use dispatch::replay_admission;
pub use dispatch::{
    IntakeOrigin, IntakeSubmission, SourceDisposition, dispatch_live_text_intake,
    finish_nonlocal_attachment_admission,
};
#[cfg(any(test, feature = "test-support"))]
pub use receive::{handle_command_panel, handle_event};
pub use start::IntakeRequest;
#[cfg(any(test, feature = "test-support"))]
pub use start::set_hosted_tui_promote_busy_for_tests;
pub(in crate::services::chat) use transition_wake::SessionTransitionCompletion;
pub(in crate::services::chat) use transition_wake::wake_installed_owner;
#[cfg(any(test, feature = "test-support"))]
pub use turn_start::claim_reserved_headless_turn;
pub use turn_start::reserve_headless_turn;
pub use turn_start::{HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome};

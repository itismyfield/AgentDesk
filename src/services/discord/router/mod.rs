pub mod enqueue_loss;
pub mod intake_dispatch;
pub mod intake_gate;
pub mod intake_queue_transaction;
pub mod message_handler;
pub mod response_format;
#[cfg(unix)]
pub use intake_gate::busy_inject::acp_steer::offer_seat;
#[cfg(any(test, feature = "test-support"))]
pub mod test_fixture;
pub use message_handler::input_payload;
mod transition_wake;
pub mod turn_start;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use super::queue_io::input_owner::ingress::TRANSIENT_HELD;
#[cfg(any(test, feature = "test-support"))]
pub use super::queue_io::transport::IntakeDeps;
pub use crate::services::cluster::intake_turn::IntakeExecution;
pub use crate::services::cluster::intake_turn::TurnKind;
#[cfg(any(test, feature = "test-support"))]
pub use intake_dispatch::abort_transient_watch_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use intake_dispatch::boot_probe;
use intake_dispatch::prepare_admitted_live_attachments;
#[cfg(any(test, feature = "test-support"))]
pub use intake_dispatch::replay_admission;
pub use intake_dispatch::{
    IntakeOrigin, IntakeSubmission, SourceDisposition, dispatch_live_text_intake,
    finish_nonlocal_attachment_admission,
};
#[cfg(any(test, feature = "test-support"))]
pub use intake_gate::busy_inject::test_support as busy_inject_support;
pub use intake_gate::{handle_command_panel, handle_event};
pub use message_handler::IntakeRequest;
#[cfg(any(test, feature = "test-support"))]
pub use message_handler::set_hosted_tui_promote_busy_for_tests;
pub(in crate::services::discord) use transition_wake::SessionTransitionCompletion;
pub(in crate::services::discord) use transition_wake::wake_installed_owner;
#[cfg(any(test, feature = "test-support"))]
pub use turn_start::claim_reserved_headless_turn;
pub use turn_start::reserve_headless_turn;
pub use turn_start::{HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome};

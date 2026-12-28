pub mod enqueue_loss;
pub mod intake_dispatch;
pub mod intake_gate;
pub mod intake_queue_transaction;
pub mod message_handler;
pub mod response_format;
#[cfg(unix)]
pub use intake_gate::busy_inject::acp_steer::offer_seat;
mod ports;
#[cfg(any(test, feature = "test-support"))]
pub mod test_fixture;
#[cfg(unix)]
pub(super) use message_handler::agy_recorded_input_readiness;
pub use message_handler::input_payload;
mod transition_wake;
pub mod turn_start;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use super::queue_io::input_owner::ingress::TRANSIENT_HELD;
pub use crate::services::cluster::intake_turn::IntakeExecution;
pub use crate::services::cluster::intake_turn::TurnKind;
#[cfg(any(test, feature = "test-support"))]
pub use intake_dispatch::abort_transient_watch_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use intake_dispatch::boot_probe;
use intake_dispatch::prepare_admitted_live_attachments;
pub(super) use intake_dispatch::prepare_catch_up_uploads;
#[cfg(any(test, feature = "test-support"))]
pub use intake_dispatch::replay_admission;
pub use intake_dispatch::start_owner_front;
pub use intake_dispatch::{
    IntakeOrigin, IntakeSubmission, SourceDisposition, admit_text_intake,
    dispatch_live_text_intake, dispatch_skill_intake, finish_nonlocal_attachment_admission,
    resolve_attachment_admission,
};
#[cfg(any(test, feature = "test-support"))]
pub use intake_gate::busy_inject::test_support as busy_inject_support;
pub(in crate::services::discord) use intake_gate::{
    TurnBotIds, TurnMessageRejection, build_reply_context, forwarded_message, is_forwarded,
    should_skip_for_missing_required_mention, thread_starter, turn_message_rejection,
};
pub use intake_gate::{handle_command_panel, handle_event};
#[cfg(any(test, feature = "test-support"))]
pub use message_handler::IntakeDeps;
#[cfg(any(test, feature = "test-support"))]
pub use message_handler::set_hosted_tui_promote_busy_for_tests;
pub use message_handler::{IntakeRequest, execute_intake_turn_core};
pub use message_handler::{
    hosted_tui_promote_readiness_blocked, start_headless_turn,
    start_reserved_headless_turn_with_owner,
};
pub(in crate::services::discord) use ports::ROUTER_PORTS;
pub(in crate::services::discord) use transition_wake::SessionTransitionCompletion;
pub(in crate::services::discord) use transition_wake::wake_installed_owner;
#[cfg(any(test, feature = "test-support"))]
pub use turn_start::claim_reserved_headless_turn;
pub use turn_start::reserve_headless_turn;
pub use turn_start::{HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome};

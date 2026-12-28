use adk_discord::services::discord::router::enqueue_loss;
mod intake_dispatch;
mod intake_gate;
use adk_discord::services::discord::router::intake_queue_transaction;
#[cfg(unix)]
pub(super) use intake_gate::busy_inject::acp_steer::offer_seat;
pub(in crate::services::discord) mod message_handler;
mod ports;
#[cfg(test)]
pub(super) mod test_fixture;
use adk_discord::services::discord::router::response_format;
#[cfg(unix)]
pub(super) use message_handler::agy_recorded_input_readiness;
pub(in crate::services::discord) use message_handler::input_payload;
mod transition_wake;
mod turn_start;

#[cfg(all(test, unix))]
pub(in crate::services::discord) use super::queue_io::input_owner::ingress::TRANSIENT_HELD;
pub(crate) use crate::services::cluster::intake_turn::IntakeExecution;
pub(crate) use crate::services::cluster::intake_turn::TurnKind;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use intake_dispatch::abort_transient_watch_for_test;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use intake_dispatch::boot_probe;
use intake_dispatch::prepare_admitted_live_attachments;
pub(super) use intake_dispatch::prepare_catch_up_uploads;
#[cfg(test)]
pub(in crate::services::discord) use intake_dispatch::replay_admission;
pub(crate) use intake_dispatch::{
    IntakeOrigin, IntakeSubmission, SourceDisposition, admit_text_intake,
    dispatch_live_text_intake, dispatch_skill_intake, finish_nonlocal_attachment_admission,
    resolve_attachment_admission, start_owner_front,
};
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use intake_gate::busy_inject::test_support as busy_inject_support;
pub(super) use intake_gate::{
    TurnBotIds, TurnMessageRejection, build_reply_context, forwarded_message, handle_command_panel,
    handle_event, is_forwarded, should_skip_for_missing_required_mention, thread_starter,
    turn_message_rejection,
};
#[cfg(test)]
pub(super) use message_handler::IntakeDeps;
#[cfg(any(test, feature = "test-support"))]
pub(super) use message_handler::set_hosted_tui_promote_busy_for_tests;
pub(crate) use message_handler::{IntakeRequest, execute_intake_turn_core};
pub(super) use message_handler::{
    hosted_tui_promote_readiness_blocked, start_headless_turn,
    start_reserved_headless_turn_with_owner,
};
pub(in crate::services::discord) use ports::ROUTER_PORTS;
pub(in crate::services::discord) use transition_wake::SessionTransitionCompletion;
pub(in crate::services::discord) use transition_wake::wake_installed_owner;
#[cfg(test)]
pub(super) use turn_start::claim_reserved_headless_turn;
pub(super) use turn_start::reserve_headless_turn;
pub(crate) use turn_start::{
    HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};

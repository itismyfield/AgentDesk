mod authorization;
#[cfg(not(feature = "test-support"))]
mod dispatch_trigger;
#[cfg(feature = "test-support")]
pub mod dispatch_trigger;
mod enqueue_loss;
#[cfg(unix)]
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) mod herdr_consent;
#[cfg(unix)]
#[cfg(feature = "test-support")]
pub mod herdr_consent;
#[cfg(not(feature = "test-support"))]
mod intake_dispatch;
#[cfg(feature = "test-support")]
pub mod intake_dispatch;
#[cfg(not(feature = "test-support"))]
mod intake_gate;
#[cfg(feature = "test-support")]
pub mod intake_gate;
#[cfg(not(feature = "test-support"))]
mod intake_queue_transaction;
#[cfg(feature = "test-support")]
pub mod intake_queue_transaction;
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) mod message_handler;
#[cfg(feature = "test-support")]
pub mod message_handler;
mod ports;
use crate::services::discord::queue_reactions::queue_status_presentation;
pub(in crate::services::discord) use message_handler::input_payload;
#[cfg(not(feature = "test-support"))]
mod response_format;
#[cfg(feature = "test-support")]
pub mod response_format;
#[cfg(not(feature = "test-support"))]
mod thread_binding;
#[cfg(feature = "test-support")]
pub mod thread_binding;
#[cfg(not(feature = "test-support"))]
mod transition_wake;
#[cfg(feature = "test-support")]
pub mod transition_wake;
#[cfg(not(feature = "test-support"))]
mod turn_start;
#[cfg(feature = "test-support")]
pub mod turn_start;

pub(crate) use crate::services::cluster::intake_turn::IntakeExecution;
pub(crate) use crate::services::cluster::intake_turn::TurnKind;
#[cfg(all(test, unix))]
pub(in crate::services::discord) use intake_dispatch::IntakeAdmission;
pub(crate) use intake_dispatch::replay_admission::deferred_execution;
pub(in crate::services::discord) use ports::ROUTER_PORTS;
pub(in crate::services::discord) use transition_wake::SessionTransitionCompletion;
#[cfg(unix)]
pub(in crate::services::discord) use transition_wake::wake_installed_owner;
pub(in crate::services::discord) fn replay_producers_dormant(channel: &str) -> bool {
    intake_dispatch::replay_admission::dormant_start(channel).is_some()
}

use intake_dispatch::prepare_admitted_live_attachments;
pub(crate) use intake_dispatch::{
    IntakeOrigin, IntakeSubmission, QueuedAdmissionDisposition, admit_queued_intake,
    admit_text_intake, checkpoint_waits_for_admission, dispatch_live_text_intake,
    dispatch_skill_intake, dispatch_text_intake, finish_admitted_queued_intake,
    finish_admitted_text_intake, finish_nonlocal_attachment_admission, live_checkpoint_waits,
    resolve_attachment_admission, start_owner_front,
};
#[cfg(test)]
pub(in crate::services::discord) use intake_gate::busy_inject::test_support as busy_inject_support;
#[cfg(test)]
pub(in crate::services::discord) use intake_gate::stale_turn::thread_guard_test_api;
pub(super) use intake_gate::{
    handle_event, should_process_turn_message, should_skip_human_slash_message,
};
#[cfg(test)]
pub(super) use message_handler::set_hosted_tui_promote_busy_for_tests;
pub(super) use message_handler::{
    IntakeDeps, defer_promoted_dispatch_if_hosted_tui_busy, hosted_tui_promote_readiness_blocked,
    start_headless_turn, start_reserved_headless_turn, start_reserved_headless_turn_with_owner,
};
pub(crate) use message_handler::{IntakeRequest, execute_intake_turn_core, start_exact_retry};
#[cfg(any(test, feature = "test-support"))]
pub(super) use turn_start::claim_reserved_headless_turn;
pub(super) use turn_start::reserve_headless_turn;
#[cfg(test)]
pub(crate) use turn_start::try_intake_runtime_transition_after_redirect;
pub(crate) use turn_start::{
    HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};

// Re-export items used across submodules
use thread_binding::{link_dispatch_thread, lookup_dispatch_info, verify_thread_accessible};

pub(in crate::services::discord) use intake_gate::busy_inject::{
    covers as live_intake_inject_covers, queued_head_covers as queued_head_inject_covers,
};

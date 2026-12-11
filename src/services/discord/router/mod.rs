mod authorization;
mod dispatch_trigger;
mod enqueue_loss;
#[cfg(unix)]
pub(in crate::services::discord) mod herdr_consent;
mod intake_dispatch;
mod intake_gate;
mod intake_queue_transaction;
pub(in crate::services::discord) mod message_handler;
mod ports;
use crate::services::discord::queue_reactions::queue_status_presentation;
pub(in crate::services::discord) use message_handler::input_payload;
mod response_format;
mod thread_binding;
mod transition_wake;
mod turn_start;

pub(crate) use crate::services::cluster::intake_turn::IntakeExecution;
pub(crate) use crate::services::cluster::intake_turn::TurnKind;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use intake_dispatch::IntakeAdmission;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use intake_dispatch::TRANSIENT_HELD;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use intake_dispatch::abort_transient_watch_for_test;
pub(crate) use intake_dispatch::replay_admission::deferred_execution;
#[cfg(unix)]
pub(in crate::services::discord) use intake_dispatch::writer_boot_held;
pub(in crate::services::discord) use ports::ROUTER_PORTS;
pub(in crate::services::discord) use transition_wake::SessionTransitionCompletion;
#[cfg(unix)]
pub(in crate::services::discord) use transition_wake::wake_installed_owner;
pub(in crate::services::discord) fn replay_producers_dormant(channel: &str) -> bool {
    intake_dispatch::replay_admission::dormant_start(channel).is_some()
}

use intake_dispatch::prepare_admitted_live_attachments;
pub(super) use intake_dispatch::prepare_catch_up_uploads;
pub(crate) use intake_dispatch::{
    IntakeOrigin, IntakeSubmission, QueuedAdmissionDisposition, admit_queued_intake,
    admit_text_intake, checkpoint_waits_for_admission, dispatch_live_text_intake,
    dispatch_skill_intake, dispatch_text_intake, finish_admitted_queued_intake,
    finish_admitted_text_intake, finish_nonlocal_attachment_admission, live_checkpoint_waits,
    resolve_attachment_admission, start_owner_front,
};
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use intake_gate::busy_inject::test_support as busy_inject_support;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use intake_gate::stale_turn::thread_guard_test_api;
pub(super) use intake_gate::{
    TurnBotIds, TurnMessageRejection, handle_event, turn_message_rejection,
};
#[cfg(any(test, feature = "test-support"))]
pub(super) use message_handler::set_hosted_tui_promote_busy_for_tests;
pub(super) use message_handler::{
    IntakeDeps, defer_promoted_dispatch_if_hosted_tui_busy, hosted_tui_promote_readiness_blocked,
    start_headless_turn, start_reserved_headless_turn, start_reserved_headless_turn_with_owner,
};
pub(crate) use message_handler::{IntakeRequest, execute_intake_turn_core, start_exact_retry};
#[cfg(any(test, feature = "test-support"))]
pub(super) use turn_start::claim_reserved_headless_turn;
pub(super) use turn_start::reserve_headless_turn;
#[cfg(any(test, feature = "test-support"))]
pub(crate) use turn_start::try_intake_runtime_transition_after_redirect;
pub(crate) use turn_start::{
    HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};

// Re-export items used across submodules
use thread_binding::{link_dispatch_thread, lookup_dispatch_info, verify_thread_accessible};

pub(in crate::services::discord) use intake_gate::busy_inject::{
    covers as live_intake_inject_covers, queued_head_covers as queued_head_inject_covers,
};

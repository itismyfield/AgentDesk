mod authorization;
mod dispatch_trigger;
mod enqueue_loss;
#[cfg(unix)]
pub(in crate::services::discord) mod herdr_consent;
mod intake_dispatch;
mod intake_gate;
mod intake_queue_transaction;
macro_rules! __upper_host_vis_9 {
    ($v0:vis) => {
$v0 mod message_handler;
    };
}

#[cfg(feature = "test-support")]
__upper_host_vis_9!(pub);
#[cfg(not(feature = "test-support"))]
__upper_host_vis_9!(pub(in crate::services::discord));
mod ports;
use crate::services::discord::queue_reactions::queue_status_presentation;
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use message_handler::input_payload;
#[cfg(feature = "test-support")]
pub use message_handler::input_payload;
mod response_format;
mod thread_binding;
mod transition_wake;
mod turn_start;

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
pub(crate) use intake_dispatch::IntakeOrigin;
pub(crate) use intake_dispatch::IntakeSubmission;
pub(crate) use intake_dispatch::QueuedAdmissionDisposition;
pub(crate) use intake_dispatch::admit_queued_intake;
pub(crate) use intake_dispatch::admit_text_intake;
#[cfg(not(feature = "test-support"))]
pub(crate) use intake_dispatch::checkpoint_waits_for_admission;
#[cfg(feature = "test-support")]
pub use intake_dispatch::checkpoint_waits_for_admission;
pub(crate) use intake_dispatch::dispatch_live_text_intake;
pub(crate) use intake_dispatch::dispatch_skill_intake;
pub(crate) use intake_dispatch::dispatch_text_intake;
pub(crate) use intake_dispatch::finish_admitted_queued_intake;
pub(crate) use intake_dispatch::finish_admitted_text_intake;
pub(crate) use intake_dispatch::finish_nonlocal_attachment_admission;
pub(crate) use intake_dispatch::live_checkpoint_waits;
pub(crate) use intake_dispatch::resolve_attachment_admission;
pub(crate) use intake_dispatch::start_owner_front;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use intake_gate::busy_inject::test_support as busy_inject_support;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use intake_gate::busy_inject::test_support as busy_inject_support;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use intake_gate::stale_turn::thread_guard_test_api;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use intake_gate::stale_turn::thread_guard_test_api;
#[cfg(not(feature = "test-support"))]
pub(super) use intake_gate::handle_event;
#[cfg(feature = "test-support")]
pub use intake_gate::handle_event;
pub(super) use intake_gate::should_process_turn_message;
pub(super) use intake_gate::should_skip_human_slash_message;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(super) use message_handler::set_hosted_tui_promote_busy_for_tests;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use message_handler::set_hosted_tui_promote_busy_for_tests;
#[cfg(not(feature = "test-support"))]
pub(super) use message_handler::IntakeDeps;
#[cfg(feature = "test-support")]
pub use message_handler::IntakeDeps;
pub(super) use message_handler::defer_promoted_dispatch_if_hosted_tui_busy;
#[cfg(not(feature = "test-support"))]
pub(super) use message_handler::hosted_tui_promote_readiness_blocked;
#[cfg(feature = "test-support")]
pub use message_handler::hosted_tui_promote_readiness_blocked;
pub(super) use message_handler::start_headless_turn;
pub(super) use message_handler::start_reserved_headless_turn;
pub(super) use message_handler::start_reserved_headless_turn_with_owner;
pub(crate) use message_handler::IntakeRequest;
#[cfg(not(feature = "test-support"))]
pub(crate) use message_handler::execute_intake_turn_core;
#[cfg(feature = "test-support")]
pub use message_handler::execute_intake_turn_core;
pub(crate) use message_handler::start_exact_retry;
#[cfg(test)]
pub(super) use turn_start::claim_reserved_headless_turn;
pub(super) use turn_start::reserve_headless_turn;
#[cfg(any(test, feature = "test-support"))]
#[cfg(not(feature = "test-support"))]
pub(crate) use turn_start::try_intake_runtime_transition_after_redirect;
#[cfg(any(test, feature = "test-support"))]
#[cfg(feature = "test-support")]
pub use turn_start::try_intake_runtime_transition_after_redirect;
pub(crate) use turn_start::{
    HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};

// Re-export items used across submodules
use thread_binding::{link_dispatch_thread, lookup_dispatch_info, verify_thread_accessible};

pub(in crate::services::discord) use intake_gate::busy_inject::covers as live_intake_inject_covers;
#[cfg(not(feature = "test-support"))]
pub(in crate::services::discord) use intake_gate::busy_inject::queued_head_covers as queued_head_inject_covers;
#[cfg(feature = "test-support")]
pub use intake_gate::busy_inject::queued_head_covers as queued_head_inject_covers;

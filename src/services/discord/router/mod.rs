mod authorization;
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
mod transition_wake;
mod turn_start;

#[cfg(feature = "test-support")]
pub mod upper_relay_test_support {
    pub use super::intake_dispatch::replay_admission::{
        PreparedEffectProjection, ReplayCandidate, ReplayPreflight, StartRefusal,
        active_replay_admission_for_tests, preflight_source, prepare_effect_start,
    };
    pub use super::intake_gate::upper_relay_test_support as intake_gate;
    pub use super::message_handler::intake_turn::placeholder_handoff::apply_bound_notice_edit_result;
    pub use super::message_handler::is_allowed_discord_attachment_url;
    pub use super::message_handler::upper_relay_pre_admission_test_support::{
        GoalCommandKind, GoalLifecycleCommand, PreAdmissionRoute, route_pre_admission,
    };
    #[cfg(unix)]
    pub use super::message_handler::{
        HostedTuiPromptReadinessSnapshot, classify_claude_tui_followup_submission,
    };
    pub use super::response_format::build_race_requeued_intervention;
    pub use super::turn_start::planned_session_strategy_event;
    pub use crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext;

    #[cfg(unix)]
    pub use super::herdr_consent::startup::interrupt_local_for_test;
    #[cfg(unix)]
    pub use super::message_handler::owner_differs_for_test;
    pub use super::message_handler::{
        fresh_routine_turn_for_test, persist_boundary_before_provider_clear_for_test,
        prelaunch_inflight_runtime_seed_from_paths, prelaunch_watcher_output_path,
        reconstruct_unowned_managed_worktree,
    };

    pub fn render_retry_prompt_context(context: &RetryPromptContext) -> Option<String> {
        super::response_format::retry_prompt_context::render(context)
    }

    pub fn format_turn_end_wip_warning_injection(warning: &str) -> Option<String> {
        super::response_format::format_turn_end_wip_warning_injection(warning)
    }
}

pub(crate) use crate::services::cluster::intake_turn::IntakeExecution;
pub(crate) use crate::services::cluster::intake_turn::TurnKind;
#[cfg(all(test, unix))]
pub(in crate::services::discord) use intake_dispatch::IntakeAdmission;
#[cfg(all(test, unix))]
pub(in crate::services::discord) use intake_dispatch::TRANSIENT_HELD;
#[cfg(test)]
pub(in crate::services::discord) use intake_dispatch::abort_transient_watch_for_test;
#[cfg(all(test, unix))]
pub(in crate::services::discord) use intake_dispatch::boot_probe;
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
#[cfg(test)]
pub(in crate::services::discord) use intake_gate::busy_inject::test_support as busy_inject_support;
#[cfg(test)]
pub(in crate::services::discord) use intake_gate::stale_turn::thread_guard_test_api;
pub(super) use intake_gate::{
    TurnBotIds, TurnMessageRejection, handle_event, turn_message_rejection,
};
#[cfg(test)]
pub(super) use message_handler::set_hosted_tui_promote_busy_for_tests;
pub(super) use message_handler::{
    IntakeDeps, defer_promoted_dispatch_if_hosted_tui_busy, hosted_tui_promote_readiness_blocked,
    start_headless_turn, start_reserved_headless_turn, start_reserved_headless_turn_with_owner,
};
pub(crate) use message_handler::{IntakeRequest, execute_intake_turn_core, start_exact_retry};
#[cfg(test)]
pub(super) use turn_start::claim_reserved_headless_turn;
pub(super) use turn_start::reserve_headless_turn;
#[cfg(test)]
pub(crate) use turn_start::try_intake_runtime_transition_after_redirect;
pub(crate) use turn_start::{
    HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};

// Re-export items used across submodules

pub(in crate::services::discord) use intake_gate::busy_inject::{
    covers as live_intake_inject_covers, queued_head_covers as queued_head_inject_covers,
};

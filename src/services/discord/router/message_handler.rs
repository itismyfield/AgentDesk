use super::super::adk_session::{build_adk_session_key, derive_adk_session_info};
use super::super::prompt_builder::{
    PromptProfiles, build_system_prompt_with_manifest, load_channel_recent_context,
};
use super::super::session_runtime::{
    WorktreeInfo, create_git_worktree, detect_worktree_conflict, resolve_channel_category,
    resolve_reusable_worktree,
};
use super::super::settings::direct_role_binding;
use super::super::*;
use super::response_format::{
    build_headless_trigger_context, build_memory_injection_plan, build_system_discord_context,
    dispatch_profile_label,
};
use super::response_format::{build_race_requeued_intervention, wrap_user_prompt_with_author};
pub use super::turn_start::reserve_headless_turn;
pub use super::turn_start::{
    HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};
use super::turn_start::{
    emit_planned_session_strategy, log_session_strategy_diagnostic,
    try_intake_runtime_transition_after_redirect,
};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::cluster::intake_turn::IntakeExecution;
use crate::services::discord::session_runtime::load_session_runtime_state;
use crate::services::discord::shared_state::{ChannelCache, TurnIo};
use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
use crate::services::provider::CancelToken;
use std::sync::Arc;
use std::sync::mpsc;
use url::Url;
pub mod attachments;
#[cfg(any(test, feature = "test-support"))]
pub use attachments::TEST_DOWNLOADS;
mod busy_retry;
mod headless_turn;
pub mod input_payload;
mod intake_turn;
pub mod latency_spans;
#[cfg(unix)]
pub mod live_tui_binding;
pub mod recorded_admission;
#[cfg(any(test, feature = "test-support"))]
pub use intake_turn::worker_entry::worker_replay_admission;
use intake_turn::{PromptContext, Running, Selection, TurnStart, Unprepared};
mod pre_admission_control;
mod provider_dispatch;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use self::provider_dispatch::{
    install_root_recovery_launch, owner_drive_for_test, start_idle_for_test, wake_drive_for_test,
};
#[path = "message_handler/intake_turn/agy_recorded.rs"]
mod agy_recorded;
pub use agy_recorded::agy_recorded_input_readiness;
mod agy_claim {
    use super::ExecutionContext;
    use crate::services::imsg_reply::agy_input;

    pub(super) fn stamp_http(state: &mut ExecutionContext) {
        if let Some(claim) = agy_input::claimed() {
            state.agy_imessage_source_sha256 = Some(claim.source.digest().to_string());
            state
                .input_origin_ids
                .retain(|id| crate::services::agents::origin_metadata::is_receipt_reference(id));
            state.input_origin_ids.push(claim.guid);
            state.logical_channel_id = Some(claim.selection.logical_channel);
        }
    }

    pub(super) fn matches(state: &ExecutionContext, claim: &agy_input::ClaimedInput) -> bool {
        state.channel_id == claim.selection.destination
            && state.logical_channel_id == Some(claim.selection.logical_channel)
            && state.user_msg_id == claim.message
            && state.request_owner_user_id == claim.author
            && state.agy_imessage_source_sha256.as_deref() == Some(claim.source.digest())
            && state.input_origin_ids.contains(&claim.guid)
    }
}
pub mod provider_isolation;
pub mod tui_followup;
pub mod turn_lifecycle;
pub mod unverified_thread_resume;
pub mod writer_turn;

pub use self::provider_dispatch::OwnerTurn;
#[cfg(unix)]
pub use self::provider_dispatch::owner_admit_start;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use self::provider_dispatch::{RootRecoveryDriveEvent, install_root_recovery_drive_probe};
pub use self::provider_dispatch::{owner_recover, owner_wake};
use self::provider_isolation::*;

use self::turn_lifecycle::cleanup_terminal_delivery_marker_after_turn_start;
pub use self::turn_lifecycle::mailbox_try_start_turn_with_terminal_marker_cleanup;

async fn try_start_intake_turn(
    shared: &Arc<SharedData>,
    channel_id: crate::domain::ids::ChannelId,
    cancel_token: Arc<CancelToken>,
    request_owner: crate::domain::ids::UserId,
    user_msg_id: crate::domain::ids::MessageId,
    session: &mut Selection,
    front: Option<crate::services::turn_orchestrator::OwnerFront>,
) -> bool {
    let started = mailbox_try_start_turn_with_terminal_marker_cleanup(
        shared,
        channel_id,
        cancel_token,
        request_owner,
        user_msg_id,
        (session.key.as_deref(), front),
    )
    .await;
    if started {
        session.refresh(shared, channel_id).await;
    }
    started
}

pub use self::attachments::{AttachmentDescriptor, describe_attachments};
pub(super) use self::attachments::{
    LocalAttachmentPreparationPermit, prepare_admitted_local_attachment,
    prepare_portable_attachments,
};
#[cfg(unix)]
pub use self::headless_turn::owner_start_session_key;
pub use self::headless_turn::{start_headless_turn, start_reserved_headless_turn_with_owner};
pub use self::intake_turn::IntakeDeps;
pub use self::intake_turn::{IntakeRequest, worker_entry::execute_intake_turn_core};
pub use self::tui_followup::hosted_tui_promote_readiness_blocked;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod test_support {
    pub use super::agy_recorded::{
        Candidate, Handoff, Input, RestartHold, Start, candidate, recorded_failure,
    };
    pub use super::headless_turn::{
        owner_start_pane, start_owner_headless, start_reserved_headless_turn_admitted,
    };
    pub use super::intake_turn::{Selection, replay_start, session_preparation};
    pub use super::provider_dispatch::{owner_input, start_failure};
}
#[cfg(any(test, feature = "test-support"))]
pub use self::tui_followup::set_hosted_tui_promote_busy_for_tests;

impl IntakeDeps<'_> {
    pub(super) async fn finish_admitted_local(
        &self,
        request: IntakeRequest,
        queued: (
            Option<std::time::Instant>,
            Option<crate::services::turn_orchestrator::QueuedRoute>,
            Option<OwnerTurn>,
        ),
        preloaded_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    ) -> Result<IntakeExecution, Error> {
        intake_turn::handle_text_message(self, request, queued, preloaded_uploads, false).await
    }
}

pub mod turn_context;
use input_payload::TurnContext;
pub(super) use input_payload::render_input_chunks;
pub use turn_context::retired_dm_target;

#[cfg(all(test, unix))]
#[path = "message_handler/provider_dispatch_hosted_reconnect_tests.rs"]
mod reconnect_tests;
#[cfg(test)]
mod session_strategy_lifecycle_tests;

use super::super::*;
#[cfg(all(test, unix))]
use super::response_format::build_race_requeued_intervention;
use super::response_format::{
    build_headless_trigger_context, build_memory_injection_plan, build_system_discord_context,
    dispatch_profile_label,
};
pub(in crate::services::discord) use super::turn_start::reserve_headless_turn;
pub(crate) use super::turn_start::{
    HeadlessTurnReservation, HeadlessTurnStartError, HeadlessTurnStartOutcome,
};
use super::turn_start::{
    emit_planned_session_strategy, log_session_strategy_diagnostic,
    try_intake_runtime_transition_after_redirect,
};
use crate::services::cluster::intake_turn::IntakeExecution;
use crate::services::discord::session_runtime::load_session_runtime_state;
use crate::services::discord::shared_state::{ChannelCache, TurnIo};
use crate::services::discord::turn_finalizer::execution_context::ExecutionContext;
use crate::services::provider::CancelToken;
use std::sync::Arc;
use url::Url;
pub(super) mod attachments;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use attachments::TEST_DOWNLOADS;
mod busy_retry;
mod headless_turn;
pub(in crate::services::discord) use adk_discord::services::discord::router::message_handler::input_payload;
#[cfg(all(test, unix))]
pub(crate) use headless_turn::replay_start_tests::Host as HeadlessHost;
mod intake_turn;
use adk_discord::services::discord::router::message_handler::latency_spans;
use adk_discord::services::discord::router::message_handler::recorded_admission;
#[cfg(test)]
pub(in crate::services::discord) use intake_turn::worker_entry::worker_replay_admission;
use intake_turn::{PromptContext, Running, Selection, TurnStart, Unprepared};
mod pre_admission_control;
mod provider_dispatch;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use self::provider_dispatch::{
    install_root_recovery_launch, owner_drive_for_test, start_idle_for_test, wake_drive_for_test,
};
#[path = "message_handler/intake_turn/agy_recorded.rs"]
mod agy_recorded;
pub(in crate::services::discord) use agy_recorded::agy_recorded_input_readiness;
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
#[path = "message_handler"]
mod provider_isolation {
    #[cfg(all(test, unix))]
    use super::*;
    pub(super) use adk_discord::services::discord::router::message_handler::provider_isolation::*;
    #[cfg(all(test, unix))]
    #[path = "provider_isolation_host_tests.rs"]
    mod host_tests;
}
use adk_discord::services::discord::router::message_handler::tui_followup;
use adk_discord::services::discord::router::message_handler::turn_lifecycle;
#[path = "message_handler"]
mod unverified_thread_resume {
    pub(super) use adk_discord::services::discord::router::message_handler::unverified_thread_resume::*;
    #[cfg(all(test, unix))]
    #[path = "unverified_thread_resume_tests.rs"]
    pub(super) mod tests;
}
use adk_discord::services::discord::router::message_handler::writer_turn;

pub(in crate::services::discord) use self::provider_dispatch::OwnerTurn;
#[cfg(unix)]
pub(in crate::services::discord) use self::provider_dispatch::owner_admit_start;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) use self::provider_dispatch::{
    RootRecoveryDriveEvent, install_root_recovery_drive_probe,
};
pub(in crate::services::discord) use self::provider_dispatch::{owner_recover, owner_wake};
use self::provider_isolation::*;

use self::turn_lifecycle::cleanup_terminal_delivery_marker_after_turn_start;
pub(in crate::services::discord) use self::turn_lifecycle::mailbox_try_start_turn_with_terminal_marker_cleanup;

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

pub(super) use self::attachments::{
    AttachmentDescriptor, LocalAttachmentPreparationPermit, describe_attachments,
    prepare_admitted_local_attachment, prepare_portable_attachments,
};
#[cfg(unix)]
pub(in crate::services::discord) use self::headless_turn::owner_start_session_key;
pub(in crate::services::discord) use self::headless_turn::{
    start_headless_turn, start_reserved_headless_turn_with_owner,
};
pub(in crate::services::discord) use self::intake_turn::IntakeDeps;
pub(crate) use self::intake_turn::{IntakeRequest, execute_intake_turn_core};
pub(in crate::services::discord) use self::tui_followup::hosted_tui_promote_readiness_blocked;
#[cfg(any(test, feature = "test-support"))]
pub(in crate::services::discord) use self::tui_followup::set_hosted_tui_promote_busy_for_tests;

pub(super) async fn finish_admitted_local(
    deps: &IntakeDeps<'_>,
    request: IntakeRequest,
    queued: (
        Option<std::time::Instant>,
        Option<crate::services::turn_orchestrator::QueuedRoute>,
        Option<OwnerTurn>,
    ),
    preloaded_uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Result<IntakeExecution, Error> {
    intake_turn::handle_text_message(deps, request, queued, preloaded_uploads, false).await
}

#[cfg(test)]
mod session_strategy_lifecycle_tests;

use adk_discord::services::discord::router::message_handler::turn_context;
use input_payload::TurnContext;
pub(super) use turn_context::render_input_chunks;
pub(in crate::services::discord) use turn_context::retired_dm_target;

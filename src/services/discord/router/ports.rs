//! The router functions every `SharedData` carries as its `RouterPorts`.

use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::SharedData;
use crate::services::discord::queue_io::transport::IntakeDeps;
use crate::services::discord::shared_state::{
    PortFuture, PromoteBlockedFuture, QueuedAdmission, QueuedRun, RouterPorts,
};
use crate::services::provider::ProviderKind;

pub(in crate::services::discord) const ROUTER_PORTS: RouterPorts = RouterPorts {
    #[cfg(unix)]
    agy_compact: |ctx, shared, token, channel, author| Box::pin(async move {
        let reservation = super::HeadlessTurnReservation::agy_compact(shared, channel).await?;
        super::start_reserved_headless_turn_with_owner(
            ctx, channel, "/compact", &author.name, author.id, shared, token, None, None, None, None, reservation,
        ).await
    }),
    #[cfg(unix)]
    owner_wake: super::message_handler::owner_wake,
    promote_readiness_blocked,
    admit_and_finish_queued,
    watch_queued_parent: |shared, http, provider, source| {
        super::intake_dispatch::boot_custody::watch_source((shared, http), provider, source, None, true);
    },
    owned_original: super::input_payload::owned_original,
    #[cfg(unix)]
    attach_restarted_herdr_source: |pool, row, channel, reader| {
        Box::pin(crate::services::discord::tui_prompt_relay::herdr_source::attach_restarted_herdr_source(
            pool, row, channel, reader,
        ))
    },
    #[cfg(unix)]
    rehydrate_codex_rollout: crate::services::discord::tui_prompt_relay::rehydration::codex_tui_rehydrated_binding_from_rollout_path,
    #[cfg(unix)]
    other_session_claimed_claude_transcripts: crate::services::discord::tui_prompt_relay::other_session_claimed_transcripts,
    #[cfg(unix)]
    resolve_rehydrated_claude_channel: crate::services::discord::tui_prompt_relay::resolve_rehydrated_claude_tmux_channel_id,
    #[cfg(unix)]
    claude_tui_launch_context: crate::services::discord::tui_prompt_relay::claude_tui_launch_context,
    #[cfg(unix)]
    owner_start_session_key,
};

fn promote_readiness_blocked<'a>(
    shared: &'a Arc<SharedData>,
    provider: &'a ProviderKind,
    channel: ChannelId,
) -> PromoteBlockedFuture<'a> {
    Box::pin(super::hosted_tui_promote_readiness_blocked(
        shared, provider, channel,
    ))
}

/// The queued admission both queue runners share: admit, run the caller's step, finish.
fn admit_and_finish_queued<'a>(
    deps: &'a IntakeDeps<'a>,
    admission: QueuedAdmission<'a>,
    after_admission: PortFuture<'a, ()>,
) -> PortFuture<'a, QueuedRun> {
    use super::QueuedAdmissionDisposition as Disposition;
    let representative = admission.intervention.message_id.get();
    let sources = admission.intervention.source_message_ids.iter();
    let sources = sources.map(|id| id.get()).collect();
    let run = async move {
        let QueuedAdmission {
            provider,
            channel_id,
            intervention,
            request_owner,
            request_owner_name,
            defer_watcher_resume,
            wait_for_completion,
            backstop_reason,
            dispatch_lease,
        } = admission;
        let admitted = match super::admit_queued_intake(
            deps,
            provider,
            channel_id,
            intervention,
            request_owner,
            request_owner_name,
            defer_watcher_resume,
            wait_for_completion,
            backstop_reason,
            dispatch_lease,
        )
        .await
        {
            Disposition::Admitted(admitted) => admitted,
            Disposition::Deferred
            | Disposition::RejectedNonPortableAttachment
            | Disposition::RejectedWriterStartup
            | Disposition::ConsumedToHold
            | Disposition::ClosedDecision => return QueuedRun::NotAdmitted,
            Disposition::RejectedRestore => return QueuedRun::RejectedRestore,
        };
        after_admission.await;
        QueuedRun::Finished(super::finish_admitted_queued_intake(deps, admitted).await)
    };
    Box::pin(crate::logging::intake_stage::merged(
        representative,
        sources,
        Box::pin(run),
    ))
}

#[cfg(unix)]
fn owner_start_session_key<'a>(
    shared: &'a Arc<SharedData>,
    channel: ChannelId,
    context: &'a serde_json::Value,
) -> PortFuture<'a, Option<String>> {
    Box::pin(super::message_handler::owner_start_session_key(
        shared, channel, context,
    ))
}

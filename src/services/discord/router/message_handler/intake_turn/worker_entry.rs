use super::*;

use crate::services::cluster::intake_turn::IntakeRequest;
use crate::services::discord::queue_io::input_owner::ingress::{self, IntakeSource};

/// Claimed workers check canonical admission without routing another delivery row.
/// Only their execution outcome may settle the original delivery.
pub(crate) async fn execute_intake_turn_core(
    http: &Arc<serenity::http::Http>,
    shared: &Arc<SharedData>,
    token: &str,
    request: IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Result<IntakeExecution, Box<dyn std::error::Error + Send + Sync>> {
    if !matches!(
        crate::services::imsg_reply::agy_input::bound_row(
            shared.pg_pool.as_ref(),
            &shared.provider,
            request.channel_id.get(),
            request.user_msg_id.get(),
            true,
        )
        .await,
        Ok(None)
    ) {
        tracing::warn!(
            channel_id = request.channel_id.get(),
            "agy queue worker input held for local custody"
        );
        return Ok(IntakeExecution::Deferred);
    }
    let replay =
        crate::logging::intake_stage::Span::start(request.user_msg_id.get(), "worker_source_proof");
    let stopped = worker_replay_admission(shared, &request).await;
    replay.finish(match &stopped {
        Some(IntakeExecution::ConsumedProtected) => "protected",
        Some(_) => "deferred",
        None => "eligible",
    });
    if let Some(stopped) = stopped {
        return Ok(stopped);
    }
    if ingress::adopt(shared, &shared.provider, request.channel_id).await != Ok(false) {
        if let Some(intake) = ingress::intake(
            shared,
            &shared.provider,
            &request,
            uploads.clone(),
            IntakeSource::RoutedWorker,
        )
        .await
        {
            return intake.worker();
        }
    }
    super::handle_text_message(
        &IntakeDeps {
            http,
            cache: None,
            ctx_for_chained_dispatch: None,
            shared,
            token,
        },
        request.preserve_on_cancel,
        request,
        (None, None, None),
        uploads,
        true,
    )
    .await
}

/// A claimed delivery keeps its existing durable payload when canonical admission cannot start it.
async fn worker_replay_admission(
    shared: &Arc<SharedData>,
    request: &IntakeRequest,
) -> Option<IntakeExecution> {
    use crate::services::cluster::intake_router_hook::owner_record::input_start;
    use crate::services::discord::router::intake_dispatch::replay_admission::{
        self as admission, ReplayPreflight,
    };
    if request.intake_outbox_id.is_none() {
        return None;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Some(IntakeExecution::Deferred);
    };
    let input = admission::discord_input(
        shared.provider.as_str(),
        request.channel_id.get(),
        request.user_msg_id.get(),
        request.source_message_ids.iter().map(|source| source.get()),
        &request.user_text,
    );
    // Physical adapters must consume the owner permit before this producer can be enabled.
    if input_start::has_custody(pool, &input).await.unwrap_or(true) {
        return Some(IntakeExecution::Deferred);
    }
    match admission::preflight_source(pool, &input).await {
        ReplayPreflight::LegacyUnprotected => None,
        ReplayPreflight::ConsumeProtected => Some(IntakeExecution::ConsumedProtected),
        ReplayPreflight::Defer(_) => Some(IntakeExecution::Deferred),
    }
}

#[cfg(test)]
mod custody_pg_tests;

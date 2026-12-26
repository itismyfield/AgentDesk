use super::*;

use crate::services::cluster::intake_turn::IntakeRequest;
use crate::services::discord::queue_io::input_owner::ingress::{self, IntakeSource};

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
    replay.finish(stopped.map_or("eligible", |(_, reason)| reason));
    if let Some((stopped, _)) = stopped {
        return Ok(stopped);
    }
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
    if matches!(
        pre_admission_control::route(&shared.provider, !uploads.is_empty(), &request.user_text),
        pre_admission_control::PreAdmissionRoute::Continue
    ) {
        return Ok(IntakeExecution::Deferred);
    }
    super::handle_text_message(
        &IntakeDeps {
            http,
            cache: None,
            ctx_for_chained_dispatch: None,
            shared,
            token,
        },
        request,
        (None, None, None),
        uploads,
        true,
    )
    .await
}

async fn worker_replay_admission(
    shared: &Arc<SharedData>,
    request: &IntakeRequest,
) -> Option<(IntakeExecution, &'static str)> {
    use crate::services::cluster::intake_router_hook::owner_record::input_start;
    use crate::services::discord::router::intake_dispatch::replay_admission::{
        self as admission, ReplayPreflight,
    };
    if request.intake_outbox_id.is_none() {
        return None;
    }
    let Some(pool) = shared.pg_pool.as_ref() else {
        return Some((IntakeExecution::Deferred, "deferred_no_pool"));
    };
    let input = admission::discord_input(
        shared.provider.as_str(),
        request.channel_id.get(),
        request.user_msg_id.get(),
        request.source_message_ids.iter().map(|source| source.get()),
        &request.user_text,
    );
    if input_start::has_custody(pool, &input).await.unwrap_or(true) {
        return Some((IntakeExecution::Deferred, "deferred_custody"));
    }
    match admission::preflight_source(pool, &input).await {
        ReplayPreflight::LegacyUnprotected => None,
        ReplayPreflight::ConsumeProtected => {
            Some((IntakeExecution::ConsumedProtected, "protected"))
        }
        ReplayPreflight::Defer(_) => Some((IntakeExecution::Deferred, "deferred_preflight")),
    }
}

#[cfg(test)]
mod custody_pg_tests;

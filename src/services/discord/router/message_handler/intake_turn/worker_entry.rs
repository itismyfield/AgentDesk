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
    let queued = ingress::takes_start(&shared.provider, request.channel_id.get());
    let stopped = worker_replay_admission(shared, &request, queued).await;
    replay.finish(stopped.map_or("eligible", |(_, reason)| reason));
    if let Some((stopped, _)) = stopped {
        return Ok(stopped);
    }
    if queued {
        let source = IntakeSource::RoutedWorker;
        let offered = ingress::intake(shared, &shared.provider, &request, uploads, source).await;
        return offered.map_or(Ok(IntakeExecution::Deferred), ingress::Intake::worker);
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

pub(in crate::services::discord) async fn worker_replay_admission(
    shared: &Arc<SharedData>,
    request: &IntakeRequest,
    queued: bool,
) -> Option<(IntakeExecution, &'static str)> {
    use crate::services::cluster::intake_router_hook::owner_record::input_start::admit_source;
    use crate::services::discord::router::intake_dispatch::replay_admission::{
        self as admission, ReplayPreflight,
    };
    let delivery = request.intake_outbox_id?;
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
    let protected = Some((IntakeExecution::ConsumedProtected, "protected"));
    match admission::preflight_source(pool, &input).await {
        ReplayPreflight::Defer(admission::ReplayDefer::UnstartedReceipt) => {
            match admit_source(
                pool,
                &input,
                Some((delivery, queued)),
                None,
                crate::services::tui_o::cutover::intake_route::input_writer,
            )
            .await
            {
                Ok(Some(row)) if row.local => None,
                Ok(Some(row)) if row.done => protected,
                _ => Some((IntakeExecution::Deferred, "deferred_custody")),
            }
        }
        ReplayPreflight::LegacyUnprotected => None,
        ReplayPreflight::ConsumeProtected => protected,
        ReplayPreflight::Defer(_) => Some((IntakeExecution::Deferred, "deferred_preflight")),
    }
}

#[cfg(test)]
mod custody_pg_tests;

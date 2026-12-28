use super::*;
use crate::services::cluster::intake_worker::{IntakeTurnPort, IntakeWorkerConfig, WorkerTurn};
use crate::services::discord::{
    health::resolve_intake_worker_runtime, router::execute_intake_turn_core,
};

pub(super) fn run_bot_maybe_spawn_intake_worker(shared: &Arc<SharedData>, provider: &ProviderKind) {
    super::owner_cleanup::spawn(shared, provider);
    let intake_routing =
        crate::services::cluster::intake_router_hook::effective_intake_routing_config();
    if intake_routing.worker_consumer_should_spawn()
        || crate::services::tui_o::cutover::intake_route::worker_required(provider.as_str())
    {
        if let Some(pool_for_intake_worker) = shared.pg_pool.clone() {
            crate::services::cluster::node_registry::register_intake_worker_provider(
                provider.as_str(),
            );
            let intake_worker_shared = shared.clone();
            let intake_worker_provider = provider.as_str().to_string();
            tokio::spawn(async move {
                let resolved_target_id =
                    crate::services::cluster::node_registry::wait_for_self_instance_id(
                        std::time::Duration::from_secs(30),
                    )
                    .await;
                if let Err(error) =
                    crate::services::cluster::node_registry::refresh_worker_node_runtime_capabilities(
                        &pool_for_intake_worker,
                        &resolved_target_id,
                    )
                    .await
                {
                    tracing::warn!("[intake_worker] runtime capability refresh failed: {error}");
                }
                let resolved_claim_owner = format!(
                    "{}:{}:{}",
                    resolved_target_id, intake_worker_provider, intake_worker_shared.token_hash
                );
                let wakeups = crate::services::discord::pg_wakeup::subscribe_intake(
                    &pool_for_intake_worker,
                    &resolved_target_id,
                    &intake_worker_provider,
                )
                .into_stream();
                crate::services::cluster::intake_worker::run_intake_worker_loop(
                    pool_for_intake_worker,
                    intake_worker_shared,
                    resolved_target_id,
                    intake_worker_provider,
                    resolved_claim_owner,
                    (IntakeWorkerConfig::default(), wakeups),
                    IntakeTurnPort {
                        execute: |shared, token, turn: WorkerTurn, uploads| {
                            Box::pin(async move {
                                let http = shared
                                    .serenity_http_or_token_fallback()
                                    .ok_or("channel owner Discord REST credentials unavailable")?;
                                let request = turn.into_request()?;
                                execute_intake_turn_core(&http, shared, token, request, uploads)
                                    .await
                            })
                        },
                        resolve_runtime: |claimant, channel| {
                            Box::pin(resolve_intake_worker_runtime(claimant, channel))
                        },
                    },
                )
                .await;
            });
        } else {
            tracing::info!(
                mode = intake_routing.mode.as_str(),
                source = intake_routing.source.as_str(),
                "[intake_worker] postgres pool unavailable — intake-node-routing worker not started"
            );
        }
    } else {
        tracing::debug!(
            mode = intake_routing.mode.as_str(),
            source = intake_routing.source.as_str(),
            "[intake_worker] intake routing disabled — worker not started"
        );
    }
}

use crate::services::chat::*;

use crate::services::chat::{
    input::start::execute_intake_turn_core, status::resolve_intake_worker_runtime,
};
use crate::services::cluster::intake_worker::{IntakeTurnPort, IntakeWorkerConfig, WorkerTurn};
use crate::services::cluster::node_registry::register_intake_worker_provider;

#[cfg(windows)]
async fn relay_ready(provider: &str) -> bool {
    use crate::services::chat::actions::control::WINDOWS_RELAY;
    use crate::services::{chat::agy_delivery::idle_scan_complete, tui_o::cutover};
    let (Some(relay), Some(boot)) = (WINDOWS_RELAY.get(), cutover::boot_snapshot()) else {
        return false;
    };
    boot.configured_id().is_some()
        && (provider != "antigravity" || boot.agy_acp_enabled())
        && crate::config::runtime_root().is_some_and(|root| idle_scan_complete(&root))
        && (relay.ready)(provider).await
}

#[cfg(any(windows, test))]
async fn worker_reconciled(restart: &RestartLifecycle) -> bool {
    let mut shutdown = restart.grant_fence().changes();
    while !restart.shutting_down.load(Ordering::Acquire) {
        let reconciled = restart.intake_worker_lifecycle.reconciled.notified();
        if restart.reconcile_done.load(Ordering::Acquire) {
            return true;
        }
        tokio::select! {
            _ = reconciled => {},
            _ = shutdown.changed() => {},
        }
    }
    false
}

pub fn run_bot_maybe_spawn_intake_worker(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let worker = shared.clone();
    let kind = provider.clone();
    crate::services::chat::recovery::boot::owner_cleanup::spawn(
        shared,
        provider,
        crate::services::chat::recovery::boot::owner_cleanup::TICK,
        move || start_worker(&worker, &kind),
    );
    #[cfg(windows)]
    if let Some(pool) = shared.pg_pool.clone() {
        let worker = shared.clone();
        crate::services::resident_loops::spawn_resident(
            format!("{}:channel_control", provider.as_str()),
            async move {
                use crate::services::chat::{
                    actions::{channel_control::receiver::consume, control::WINDOWS_RELAY},
                    agy_delivery::idle_scan_complete,
                    pg_wakeup::{self, Topic},
                };
                use crate::services::cluster::node_registry::resolve_self_instance_id_without_config;
                if !worker_reconciled(&worker.restart).await {
                    return;
                }
                let mut wake = pg_wakeup::subscribe(&pool, Topic::ChannelControl);
                let local = resolve_self_instance_id_without_config();
                let provider = worker.provider.as_str();
                while !pool.is_closed() && !worker.restart.shutting_down.load(Ordering::Acquire) {
                    wake.begin_read();
                    if WINDOWS_RELAY.get().is_some()
                        && crate::config::runtime_root()
                            .is_some_and(|root| idle_scan_complete(&root))
                        && let Some(registry) = worker.health_registry()
                        && let Err(error) =
                            consume(&pool, &registry, &local, &worker.token_hash, provider).await
                    {
                        tracing::warn!(%error,"channel control read failed");
                    }
                    tokio::select! {()=wake.changed()=>{},()=tokio::time::sleep(std::time::Duration::from_secs(4))=>{}}
                }
            },
        );
    }
}

fn start_worker(shared: &Arc<SharedData>, provider: &ProviderKind) -> bool {
    let intake_routing =
        crate::services::cluster::intake_router_hook::effective_intake_routing_config();
    if intake_routing.worker_consumer_should_spawn()
        || crate::services::tui_o::cutover::intake_route::worker_required(provider.as_str())
    {
        if let Some(pool_for_intake_worker) = shared.pg_pool.clone() {
            #[cfg(unix)]
            register_intake_worker_provider(provider.as_str());
            let intake_worker_shared = shared.clone();
            let intake_worker_provider = provider.as_str().to_string();
            tokio::spawn(async move {
                #[cfg(windows)]
                {
                    if !worker_reconciled(&intake_worker_shared.restart).await {
                        return;
                    }
                    if !relay_ready(&intake_worker_provider).await {
                        tracing::warn!(
                            provider = intake_worker_provider,
                            "Windows relay unavailable"
                        );
                        return;
                    }
                    register_intake_worker_provider(&intake_worker_provider);
                }
                let resolved_target_id =
                    crate::services::cluster::node_registry::wait_for_self_instance_id(
                        std::time::Duration::from_secs(30),
                    )
                    .await;
                crate::services::chat::recovery::boot::owner_cleanup::publish_routing_owner(
                    &intake_worker_shared,
                    &intake_worker_shared.provider,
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
                let wakeups = crate::services::chat::pg_wakeup::subscribe_intake(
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
                                let request = turn.into_request()?;
                                let io = shared
                                    .turn_io(request.channel_id)
                                    .ok_or("channel owner Discord REST credentials unavailable")?;
                                execute_intake_turn_core(io, shared, token, request, uploads).await
                            })
                        },
                        resolve_runtime: |claimant, channel| {
                            Box::pin(resolve_intake_worker_runtime(claimant, channel))
                        },
                    },
                )
                .await;
            });
            return true;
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
    false
}

#[cfg(test)]
#[path = "boot/tests"]
mod tests {
    use super::*;

    #[tokio::test]
    async fn windows_handback_gateway_keeps_overlapping_inputs_after_reconcile() {
        use crate::services::chat::queue::input_owner::ingress::{Intake, IntakeSource, intake};
        use crate::services::chat::recovery::boot::shared_data::tests::shared_data_without_policy_for_tests;
        use crate::services::cluster::intake_turn::{IntakeRequest, TurnKind};
        use crate::services::turn_orchestrator::read_channel_queue;
        let _root = crate::config::TestRuntimeRootGuard::new();
        let registry = status::runtime_registry::runtime_registry()
            .unwrap_or_else(|| Arc::new(crate::services::chat::outbound::registry::new_registry()));
        let mut shared = shared_data_without_policy_for_tests(
            &registry,
            None,
            Default::default(),
            #[cfg(unix)]
            None,
        );
        let data = Arc::get_mut(&mut shared).unwrap();
        data.provider = ProviderKind::Antigravity;
        data.owner_wake = |_, _| {};
        let channel = ChannelId::new(723415);
        let offer = async |id: u64, source| {
            let request = IntakeRequest {
                intake_outbox_id: None,
                channel_id: channel,
                user_msg_id: id.into(),
                source_message_ids: vec![],
                request_owner: 42.into(),
                request_owner_name: "author".into(),
                user_text: format!("input {id}"),
                reply_to_user_message: false,
                defer_watcher_resume: false,
                wait_for_completion: false,
                merge_consecutive: false,
                reply_context: None,
                has_reply_boundary: true,
                dm_hint: None,
                turn_kind: TurnKind::Foreground,
                prompt_origin: Default::default(),
                preserve_on_cancel: true,
            };
            intake(&shared, &shared.provider, &request, vec![], source).await
        };
        let receive = async {
            if !worker_reconciled(&shared.restart).await {
                return None;
            }
            offer(940_000_007_290_502, IntakeSource::RoutedWorker).await
        };
        let (routed, ()) =
            tokio::join!(biased; receive, async { mark_reconcile_complete(&shared) });
        assert_eq!(routed, Some(Intake::Accepted));
        assert_eq!(
            offer(940_000_007_290_503, IntakeSource::Live).await,
            Some(Intake::Accepted)
        );
        assert_eq!(
            offer(940_000_007_290_502, IntakeSource::RoutedWorker).await,
            Some(Intake::Accepted)
        );
        let saved = read_channel_queue(&shared.provider, &shared.token_hash, channel)
            .unwrap()
            .unwrap();
        assert_eq!(
            saved
                .into_items()
                .into_iter()
                .map(|item| item.text)
                .collect::<Vec<_>>(),
            ["input 940000007290502", "input 940000007290503"]
        );
    }
}

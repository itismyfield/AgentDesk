use std::sync::Arc;

pub(in crate::services::discord) use crate::services::discord::gateway_tenure::*;
use crate::services::discord::{
    ChannelId, SharedData, load_pending_dispatch_markers, shared_state::RestartWork,
};
use crate::services::provider::ProviderKind;

pub(in crate::services::discord) fn register_candidates(
    shared: &SharedData,
    provider: &ProviderKind,
    checkpoints: Vec<ChannelId>,
) {
    use crate::services::turn_orchestrator::pending_queue_persistence::boot_queue_channels;
    if shared.restart.channel_recovery.get().is_some() {
        return;
    }
    let (queues, owners) = boot_queue_channels(provider, &shared.token_hash);
    let mut candidates: Vec<_> = checkpoints
        .into_iter()
        .map(|id| (id, RestartWork::History))
        .collect();
    candidates.extend(queues.into_iter().map(|id| (id, RestartWork::Queue)));
    candidates.extend(owners.into_iter().map(|id| (id, RestartWork::Owner)));
    candidates.extend(
        load_pending_dispatch_markers(provider, &shared.token_hash)
            .into_iter()
            .map(|marker| (marker.channel_id, RestartWork::Dispatch)),
    );
    candidates.extend(
        super::inflight::load_inflight_states_for_sweep(provider)
            .into_iter()
            .map(|(row, _)| (ChannelId::new(row.channel_id), RestartWork::Inflight)),
    );
    #[cfg(unix)]
    candidates.extend(
        super::super::router::herdr_consent::startup::pending_channels(provider)
            .into_iter()
            .map(|id| (ChannelId::new(id), RestartWork::Consent)),
    );
    shared.register_restart_recovery(candidates);
}

pub(super) async fn register_checkpoints(
    shared: &SharedData,
    provider: &ProviderKind,
    foreign: &std::collections::HashSet<u64>,
    candidates: &std::collections::BTreeMap<u64, super::CatchUpChannelCandidate>,
) {
    let settings = shared.settings.read().await;
    let channels = candidates
        .values()
        .filter(|candidate| {
            (candidate.disk_checkpoint.is_some()
                || super::scan_progress::has_file(provider, candidate.channel_id)
                || shared
                    .catch_up_retry_pending
                    .contains_key(&candidate.channel_id))
                && super::o_threads::candidate_allowed(&settings, provider, candidate, foreign)
        })
        .map(|candidate| candidate.channel_id)
        .collect();
    drop(settings);
    register_candidates(shared, provider, channels);
}

async fn sweep(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    let api = super::SerenityCatchUpDiscordApi { http };
    let pending = super::collect_catch_up_retry_pending_channels(shared);
    let mut deps =
        super::CatchUpDeps::new(&api, shared, provider).with_pending_retry_channels(&pending);
    deps.boot = true;
    super::run_catch_up_sweep(deps).await;
}

fn finish(shared: &Arc<SharedData>) {
    for channel in shared.remaining_restart_work(RestartWork::History) {
        shared.finish_restart_work(channel, RestartWork::History);
    }
}

/// Boot catch-up; a provisional tenure runs it once more when it would settle.
pub(in crate::services::discord) async fn boot_catch_up(
    http: &Arc<poise::serenity_prelude::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
) {
    match history_allowed(shared, provider, system_sample()).await {
        Ok(()) => {
            sweep(http, shared, provider).await;
            finish(shared);
        }
        Err(Some(wait)) => {
            let Some(seq) = tenure_sequence(shared) else {
                return register_candidates(shared, provider, Vec::new());
            };
            if let Some(root) = super::runtime_store::last_message_root() {
                let bindings = super::settings::list_registered_channel_bindings();
                let foreign =
                    super::channels_owned_by_other_providers(&bindings, provider.as_str());
                let (candidates, _) = super::collect_catch_up_channel_candidates_with_bindings(
                    &root.join(provider.as_str()),
                    provider,
                    bindings,
                );
                register_checkpoints(shared, provider, &foreign, &candidates).await;
            }
            let (http, shared, provider) = (http.clone(), shared.clone(), provider.clone());
            crate::services::discord::task_supervisor::spawn_observed(
                "catch_up_after_provisional_tenure",
                async move {
                    tokio::time::sleep(wait).await;
                    let current = tenure_sequence(&shared);
                    let stopping = shared
                        .restart
                        .shutting_down
                        .load(std::sync::atomic::Ordering::Acquire);
                    if current == Some(seq) && !stopping {
                        sweep(&http, &shared, &provider).await;
                    }
                    finish(&shared);
                },
            );
        }
        Err(None) => {}
    }
    register_candidates(shared, provider, Vec::new());
}

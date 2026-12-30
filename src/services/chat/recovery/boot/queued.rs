use super::super::session_runtime::resolve_queued_channel_binding_status;
use super::super::*;

#[cfg(any(test, feature = "test-support"))]
use super::*;
use crate::services::chat::shared_state::RestartWork;
use std::collections::HashSet;
#[cfg(all(test, unix))]
#[path = "."]
mod native_input {
    pub(in crate::services::chat) use super::super::native_input::*;
    #[path = "../../input/boot_native_tests.rs"]
    mod tests;
}

#[cfg(test)]
#[path = "queued_s2a_tests.rs"]
mod s2a_tests;

#[path = "."]
mod held {
    pub(super) use super::super::queued_recovery_held::standby_channel_owned;
    #[cfg(test)]
    #[path = "queued_held_tests.rs"]
    mod tests;
}

fn owner_channels(_shared: &SharedData, files: Vec<ChannelId>) -> Vec<ChannelId> {
    #[cfg(unix)]
    let mut files = files;
    #[cfg(unix)]
    if let Some(native) = _shared.restart.native_channel_owners.get() {
        files.extend(native.recovery_channels().map(ChannelId::new));
    }
    files
}

fn disk_candidates(
    shared: &SharedData,
    provider: &ProviderKind,
    expand: impl FnOnce(Vec<ChannelId>) -> Vec<ChannelId>,
) -> Vec<(ChannelId, RestartWork)> {
    use crate::services::turn_orchestrator::boot_queue_channels;
    let (queues, owners) = boot_queue_channels(provider, &shared.token_hash);
    let mut candidates: Vec<_> = queues
        .into_iter()
        .map(|id| (id, RestartWork::Queue))
        .collect();
    let owners = expand(owners);
    candidates.extend(owners.into_iter().map(|id| (id, RestartWork::Owner)));
    candidates
}

pub fn register_candidates(
    shared: &SharedData,
    provider: &ProviderKind,
    mut history: std::collections::HashMap<ChannelId, bool>,
) {
    if shared.restart.channel_recovery.get().is_some() {
        return;
    }
    let expand = |files| owner_channels(shared, files);
    let mut candidates = disk_candidates(shared, provider, expand);
    for (channel, _) in &candidates {
        if let Some(required) = history.get_mut(channel) {
            *required = true;
        }
    }
    candidates.extend(
        history
            .into_iter()
            .filter_map(|(channel, required)| required.then_some((channel, RestartWork::History))),
    );
    shared.register_restart_recovery(candidates);
}

pub async fn restore_worker_queues(shared: &Arc<SharedData>, provider: &ProviderKind) {
    let Some(_io) = shared.turn_io() else {
        tracing::error!(
            provider = provider.as_str(),
            "runner queue recovery needs Discord REST credentials"
        );
        return;
    };
    restore_queued_work(shared, provider).await;
    complete_active_reconcile(shared).await;
    spawn_turn_completion_idle_queue_listener(shared.clone(), provider.clone());
}

pub async fn restore_standby_queues(shared: &Arc<SharedData>, provider: &ProviderKind) {
    use crate::services::turn_orchestrator::read_channel_queue;
    let candidates = disk_candidates(shared, provider, std::convert::identity);
    let mut channels: HashSet<_> = candidates.iter().map(|(id, _)| *id).collect();
    shared.register_restart_recovery(
        candidates
            .into_iter()
            .chain(channels.iter().map(|&id| (id, RestartWork::History))),
    );
    channels.retain(|id| shared.restart_work_in_scope(*id, RestartWork::Owner));
    if channels.is_empty() {
        return;
    }
    let Some(http) = shared.turn_io() else {
        return;
    };
    let boot = crate::services::tui_o::cutover::boot_snapshot();
    let Ok(local) = super::instance::local_id(
        boot.as_ref().and_then(|b| b.configured_id()),
        Duration::from_secs(10),
    )
    .await
    else {
        return;
    };
    let token = &shared.token_hash;
    super::owner_execution::prepare_queued(shared.pg_pool.as_ref(), provider, &channels).await;
    for channel in channels {
        let Ok(Some(snapshot)) = read_channel_queue(provider, token, channel) else {
            continue;
        };
        let sources = snapshot.held_sources().owed;
        if !matches!(
            resolve_queued_channel_binding_status(&http, provider, channel).await,
            RuntimeChannelBindingStatus::Owned
        ) || !held::standby_channel_owned(shared, provider, channel, &local, sources).await
        {
            tracing::warn!(%channel, "standby queue recovery kept unproven execution held");
            continue;
        }
        if super::super::input::start::provider_dispatch::owner_recover(shared, channel).await {
            shared.finish_restart_work(channel, RestartWork::Owner);
            shared.finish_restart_work(channel, RestartWork::History);
        }
    }
}

pub async fn restore_queued_work(shared: &Arc<SharedData>, provider: &ProviderKind) {
    register_candidates(shared, provider, Default::default());
    crate::services::turn_orchestrator::report_queue_recovery(provider, &shared.token_hash);
    {
        let files = crate::services::turn_orchestrator::v2_channels(provider, &shared.token_hash);
        let channels: std::collections::HashSet<_> = owner_channels(shared, files)
            .into_iter()
            .filter(|channel| shared.restart_work_in_scope(*channel, RestartWork::Owner))
            .collect();
        super::owner_execution::prepare_queued(shared.pg_pool.as_ref(), provider, &channels).await;
        #[cfg(windows)]
        let (native, ordinary) = (Vec::new(), channels.iter().copied().collect::<Vec<_>>());
        #[cfg(unix)]
        let owners = shared.restart.native_channel_owners.get();
        #[cfg(unix)]
        let (native, ordinary): (Vec<_>, Vec<_>) = channels.iter().copied().partition(|channel| {
            *provider == ProviderKind::Claude
                && (crate::services::tui_o::writer::host::channel_accepts(channel.get())
                    || owners.is_some_and(|owners| owners.knows(channel.get())))
        });
        let recover = |channel| async move {
            super::super::input::start::provider_dispatch::owner_recover(shared, channel).await;
            shared.finish_restart_work(channel, RestartWork::Owner);
        };
        futures::future::join(
            futures::future::join_all(native.into_iter().map(recover)),
            async {
                for channel in ordinary {
                    recover(channel).await;
                }
            },
        )
        .await;
        for channel in shared.remaining_restart_work(RestartWork::Owner) {
            shared.finish_restart_work(channel, RestartWork::Owner);
        }
        #[cfg(unix)]
        super::super::queue::input_owner::early_pending::sweep_boot_outside_recovery(
            shared, &channels,
        )
        .await;
    }
}

pub async fn complete_active_reconcile(shared: &Arc<SharedData>) {
    mark_reconcile_complete(shared);
    for channel in
        crate::services::turn_orchestrator::v2_channels(&shared.provider, &shared.token_hash)
    {
        super::super::input::wake_installed_owner(shared, channel).await;
    }
}

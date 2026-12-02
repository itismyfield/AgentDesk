use super::*;
use crate::services::discord::router::message_handler::{OwnerRecovery, owner_recover_guarded};
use crate::services::turn_orchestrator::{clear_replay_blocked, v2_boot_channels, v2_queue};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Target {
    channel: ChannelId,
    path: PathBuf,
    namespace: String,
    generation: u64,
}

impl Target {
    fn at(shared: &SharedData, channel: ChannelId) -> Option<Self> {
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            shared,
            &shared.provider,
            channel,
        );
        let (path, namespace) = v2_queue(&persistence, channel).ok()?;
        Some(Self {
            channel,
            path,
            namespace,
            generation: shared.restart.current_generation,
        })
    }
}

static RECOVERING: std::sync::LazyLock<Mutex<HashSet<Target>>> =
    std::sync::LazyLock::new(Default::default);

fn recovering() -> std::sync::MutexGuard<'static, HashSet<Target>> {
    RECOVERING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Retry {
    target: Target,
    ownership: Option<u64>,
}

impl Drop for Retry {
    fn drop(&mut self) {
        recovering().remove(&self.target);
    }
}

pub(super) fn recovering_channels(
    shared: &SharedData,
    channels: &[ChannelId],
) -> HashSet<ChannelId> {
    let targets = channels
        .iter()
        .filter_map(|channel| Target::at(shared, *channel))
        .collect::<Vec<_>>();
    let recovering = recovering();
    targets
        .into_iter()
        .filter(|target| recovering.contains(target))
        .map(|target| target.channel)
        .collect()
}

pub(super) fn spawn_retries(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    mut deferred_catch_up: HashSet<ChannelId>,
) {
    let mut channels: HashSet<_> = v2_boot_channels(provider, &shared.token_hash)
        .into_iter()
        .collect();
    channels.extend(deferred_catch_up.iter().copied());
    let gate = crate::services::tui_o::ownership::gate(provider.as_str());
    let ownership = gate.current().epoch();
    for channel in channels {
        let Some(target) = Target::at(shared, channel) else {
            continue;
        };
        if !recovering().insert(target.clone()) {
            continue;
        }
        let retry = Retry { target, ownership };
        let deferred = deferred_catch_up.remove(&channel);
        let (http, shared) = (http.clone(), shared.clone());
        crate::services::discord::task_supervisor::spawn_observed(
            "queue_owner_boot_retry",
            retry.run(http, shared, deferred),
        );
    }
}

impl Retry {
    async fn run(
        self,
        http: Arc<serenity::Http>,
        shared: Arc<SharedData>,
        mut deferred_catch_up: bool,
    ) {
        let target = &self.target;
        let channel = target.channel;
        let gate = crate::services::tui_o::ownership::gate(shared.provider.as_str());
        let mut ownership_changes = gate.subscribe();
        let valid = || {
            !shared.restart.shutting_down.load(Ordering::Acquire)
                && runtime_store::load_generation() <= target.generation
                && self
                    .ownership
                    .is_none_or(|epoch| gate.current().epoch() == Some(epoch))
                && Target::at(&shared, channel).as_ref() == Some(target)
        };
        while valid() && !shared.restart.reconcile_done.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        for attempt in 0.. {
            if !valid()
                || resolve_runtime_channel_binding_status(&http, channel).await
                    == RuntimeChannelBindingStatus::Unowned
                || !valid()
            {
                return;
            }
            let outcome = owner_recover_guarded(&shared, channel, valid).await;
            if valid()
                && deferred_catch_up
                && !clear_replay_blocked(&shared.provider, &shared.token_hash, channel)
            {
                deferred_catch_up = false;
                refresh_last_message_id(&shared, channel);
                crate::services::discord::catch_up::tenure_gate::boot_catch_up_for_channel(
                    &http,
                    &shared,
                    &shared.provider,
                    channel,
                )
                .await;
            }
            if !matches!(outcome, OwnerRecovery::Retry(_)) {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(held::backoff(attempt)) => {}
                _ = ownership_changes.changed(), if self.ownership.is_some() => {}
            }
        }
    }
}

fn refresh_last_message_id(shared: &SharedData, channel: ChannelId) {
    if let Some(checkpoint) =
        runtime_store::load_last_message_id(shared.provider.as_str(), channel.get())
    {
        shared
            .last_message_ids
            .entry(channel)
            .and_modify(|prior| *prior = (*prior).max(checkpoint))
            .or_insert(checkpoint);
    }
}

use super::super::{idle_relay_drift, inflight, terminal_delivery_custody, tmux_watcher_registry};
use super::{ChannelId, ProviderKind, SharedData, TmuxMirrorEpoch, with_tmux_source_authority};
use crate::services::discord::outbound::{
    delivery_record::delivery_record_path, receipt_index::read_receipt_index_at,
};
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding, binding_events};
use crate::services::tui_turn_state::jsonl_relay_inactive;
use std::path::Path;
use std::time::Duration;

impl SharedData {
    pub fn relay_settlement_clear(&self, channel: ChannelId) -> bool {
        use super::super::delivery_lease_cell::LeaseSnapshot;

        !self
            .turn_finalizer
            .guarded_finish_residues()
            .contains_key(&channel)
            && self
                .tmux_relay_coords
                .get(&channel)
                .is_none_or(|coord| matches!(coord.delivery_lease.read(), LeaseSnapshot::Unleased))
            && self
                .restart
                .native_channel_owners
                .get()
                .is_none_or(|owners| match owners.opened(channel.get()) {
                    Some(owner) => owner
                        .try_lock()
                        .is_ok_and(|store| !store.settlement().native_retry_pending()),
                    None => !owners.knows(channel.get()),
                })
    }
}

impl TmuxMirrorEpoch {
    pub fn matches_retired_execution(name: &str, generation: i64, nonce: &str) -> bool {
        crate::services::session_host::try_with_tmux_source_authority(name, |authority| {
            Self::read(authority).is_some_and(|epoch| {
                epoch.marker_allows_eviction
                    && epoch.generation == generation
                    && epoch.nonce.as_deref() == Some(nonce)
                    && matches!(
                        dedupe::runtime_observation_under_source_authority(authority),
                        dedupe::RuntimeObservation::Missing
                    )
            })
        }) == Some(true)
    }

    fn bound_source(
        &self,
        provider: &ProviderKind,
        name: &str,
        channel: u64,
        binding: &TuiRuntimeBinding,
    ) -> Option<binding_events::SourceId> {
        let source = binding_events::single_execution_source(
            &binding_events::log_path(channel).ok()??,
            channel,
            provider.as_str(),
            name,
            self.nonce.as_deref()?,
        )?;
        (binding.session_id.as_deref() == Some(source.session_id.as_str())
            && Path::new(&binding.output_path) == source.path
            && Path::new(binding.relay_output_path()) == source.path)
            .then_some(source)
    }

    pub fn evict_confirmed_orphan(
        &self,
        shared: &SharedData,
        provider: &ProviderKind,
        name: &str,
        binding: Option<&TuiRuntimeBinding>,
        channels: (Option<u64>, u64),
        restored_owner: Option<ChannelId>,
    ) -> Option<()> {
        let (mirror_channel, loss_channel) = channels;
        let route = restored_owner.zip(binding);
        if let Some((channel, _)) = route {
            let pending = tokio::runtime::Handle::try_current()
                .ok()?
                .block_on(async {
                    tokio::time::timeout(
                        super::MIRROR_LOOKUP_BUDGET,
                        shared.turn_finalizer.pending_channels_for_health(),
                    )
                    .await
                })
                .ok()??;
            if pending.contains(&channel) || mirror_channel.is_some_and(|id| id != channel.get()) {
                return None;
            }
        }
        with_tmux_source_authority(name, |authority| {
            let watchers = &shared.tmux_watchers;
            let still_orphaned = || {
                !watchers.has_live_watcher_handle(name)
                    && watchers.owner_channel_for_tmux_session(name) == restored_owner
            };
            if !self.marker_allows_eviction || !self.is_current(authority) || !still_orphaned() {
                return None;
            }
            let mut settled = false;
            if let Some((channel, binding)) = route
                && let Some(source) = self.bound_source(provider, name, channel.get(), binding)
            {
                let path = delivery_record_path(provider, channel.get())?;
                settled = matches!(
                    inflight::load_inflight_state_read_only_result(provider, channel.get()),
                    Ok(None)
                ) && terminal_delivery_custody::retains_channel(channel.get())
                    == Ok(false)
                    && jsonl_relay_inactive(
                        provider,
                        &source.path,
                        (source.dev, source.ino),
                        Duration::ZERO,
                        |eof| {
                            binding.relay_last_offset() == eof
                                && read_receipt_index_at(&path).settles_transcript(
                                    provider,
                                    name,
                                    self.generation,
                                    eof,
                                )
                        },
                    )
                    && shared.relay_settlement_clear(channel);
                if !settled {
                    return None;
                }
            }
            if !self.is_current(authority) {
                return None;
            }
            let removed = {
                let registry = tmux_watcher_registry::lock_tmux_watcher_registry();
                if !still_orphaned() {
                    return None;
                }
                let removed = dedupe::evict_tmux_mirror_if_current_under_source_authority(
                    authority,
                    binding,
                    mirror_channel,
                )?;
                if settled && removed {
                    watchers.clear_restored_owner_locked(&registry, name);
                }
                removed
            };
            if provider == &ProviderKind::Claude && binding.is_some() {
                dedupe::forget_hook_adopted_claude_session_id(name);
            }
            let permanent_loss_count =
                idle_relay_drift::record_confirmed_dead_orphan_loss(provider, name, loss_channel);
            if removed && (!settled || permanent_loss_count > 0) {
                tracing::warn!(
                    tmux_session_name = name,
                    provider = provider.as_str(),
                    permanent_loss_count,
                    "evicted stale dedupe mirror for dead/orphaned TUI session"
                );
            } else if removed {
                tracing::debug!(
                    tmux_session_name = name,
                    provider = provider.as_str(),
                    "retired settled TUI session"
                );
            }
            Some(())
        })
    }
}

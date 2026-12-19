use super::super::{idle_relay_drift, inflight, terminal_delivery_custody, tmux_watcher_registry};
use super::{ChannelId, ProviderKind, SharedData, TmuxMirrorEpoch, with_tmux_source_authority};
use crate::services::tui_prompt_dedupe::{self as dedupe, TuiRuntimeBinding};

impl TmuxMirrorEpoch {
    fn retired_route_is_settled(
        &self,
        shared: &SharedData,
        provider: &ProviderKind,
        name: &str,
        binding: &TuiRuntimeBinding,
        channel: ChannelId,
    ) -> bool {
        use crate::services::discord::outbound::{
            delivery_record::delivery_record_path, receipt_index::read_receipt_index_at,
        };
        use dedupe::binding_events::{BindingEvent, BindingTarget, records_strict};
        use std::os::unix::fs::MetadataExt;
        use std::path::Path;

        let Some(nonce) = self.nonce.as_deref() else {
            return false;
        };
        let Ok(Ok(events)) = records_strict(channel.get()) else {
            return false;
        };
        let mut pane = events.iter().filter(|event| event.tmux_session == name);
        let Some(current) = pane.next_back() else {
            return false;
        };
        let source = match &current.new {
            BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => source,
            _ => return false,
        };
        let exact = |event: &BindingEvent| {
            event.provider == provider.as_str()
                && event.channel_id == channel.get()
                && event.execution_nonce.as_deref() == Some(nonce)
                && event.old.as_ref().is_none_or(|old| old == source)
                && event.parent_hint.is_none()
                && match &event.new {
                    BindingTarget::Source(bound)
                    | BindingTarget::Resolved { source: bound, .. } => bound == source,
                    BindingTarget::Pending { .. } => matches!(
                        &current.new, BindingTarget::Resolved { pending_seq, .. } if *pending_seq == event.seq
                    ),
                    BindingTarget::Rejected { .. } => false,
                }
        };
        if !exact(current)
            || !pane.all(exact)
            || binding.session_id.as_deref() != Some(source.session_id.as_str())
            || Path::new(&binding.output_path) != source.path
            || Path::new(binding.relay_output_path()) != source.path
            || binding.relay_last_offset() != 0
            || !matches!(
                inflight::load_inflight_state_read_only_result(provider, channel.get()),
                Ok(None)
            )
            || shared
                .turn_finalizer
                .guarded_finish_residues()
                .contains_key(&channel)
            || terminal_delivery_custody::retains_channel(channel.get()) != Ok(false)
        {
            return false;
        }
        let Some(path) = delivery_record_path(provider, channel.get()) else {
            return false;
        };
        read_receipt_index_at(&path).no_pending_delivery()
            && std::fs::symlink_metadata(&source.path).is_ok_and(|meta| {
                meta.is_file()
                    && meta.len() == 0
                    && (meta.dev(), meta.ino()) == (source.dev, source.ino)
            })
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
        with_tmux_source_authority(name, |authority| {
            let watchers = &shared.tmux_watchers;
            let still_orphaned = || {
                !watchers.has_live_watcher_handle(name)
                    && watchers.owner_channel_for_tmux_session(name) == restored_owner
            };
            if !self.marker_allows_eviction || !self.is_current(authority) || !still_orphaned() {
                return None;
            }
            let forget_owner = restored_owner
                .zip(binding)
                .is_some_and(|(channel, binding)| {
                    self.retired_route_is_settled(shared, provider, name, binding, channel)
                });
            let removed = dedupe::evict_tmux_mirror_if_current_under_source_authority(
                authority,
                binding,
                mirror_channel,
            )?;
            if forget_owner && self.is_current(authority) {
                let registry = tmux_watcher_registry::lock_tmux_watcher_registry();
                if still_orphaned() {
                    watchers.clear_restored_owner_locked(&registry, name);
                }
            }
            if provider == &ProviderKind::Claude && binding.is_some() {
                dedupe::forget_hook_adopted_claude_session_id(name);
            }
            let permanent_loss_count =
                idle_relay_drift::record_confirmed_dead_orphan_loss(provider, name, loss_channel);
            if removed {
                tracing::warn!(
                    tmux_session_name = name,
                    provider = provider.as_str(),
                    permanent_loss_count,
                    "evicted stale dedupe mirror for dead/orphaned TUI session"
                );
            }
            Some(())
        })
    }
}

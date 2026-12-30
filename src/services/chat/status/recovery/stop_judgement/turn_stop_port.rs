use crate::db::dispatched_sessions::termination::KillExecution;
use std::sync::Arc;

use crate::domain::ids::ChannelId;
use futures::future::BoxFuture;

use super::ProviderChannelStop;
use crate::domain::provider::ProviderKind;
use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::chat::status::{self, HealthRegistry, PendingQueueSnapshot};
use crate::services::chat::{SharedData, host_teardown_gate};
use crate::services::runtime_ports::{PendingQueueView, RuntimeTurnStopResult, TurnStopPort};

impl PendingQueueView for PendingQueueSnapshot {
    fn queue_depth(&self) -> usize {
        self.queue_depth
    }

    fn disk_present(&self) -> Option<bool> {
        self.disk_present
    }

    fn message_ids(&self) -> &[u64] {
        &self.message_ids
    }
}

impl TurnStopPort for HealthRegistry {
    type Shared = SharedData;
    type Judged = ProviderChannelStop;
    type Snapshot = PendingQueueSnapshot;

    fn judge_provider_channel_stop<'a>(
        &'a self,
        provider_name: &'a str,
        channel: ChannelId,
    ) -> BoxFuture<'a, ProviderChannelStop> {
        Box::pin(super::judge_provider_channel_stop(
            self,
            provider_name,
            channel,
        ))
    }

    fn stop_judged_provider_channel<'a>(
        &'a self,
        judged: ProviderChannelStop,
        reason: &'a str,
        cleanup_policy: TmuxCleanupPolicy,
    ) -> BoxFuture<'a, Option<RuntimeTurnStopResult>> {
        Box::pin(super::stop_judged_provider_channel(
            judged,
            reason,
            cleanup_policy,
        ))
    }

    fn stop_channel_runtime<'a>(
        &'a self,
        shared: &'a Arc<SharedData>,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        reason: &'a str,
        cleanup_policy: TmuxCleanupPolicy,
        approved: (Option<Option<&'a str>>, Option<&'a KillExecution>),
    ) -> BoxFuture<'a, RuntimeTurnStopResult> {
        let stop = super::stop_channel_runtime;
        Box::pin(stop(
            shared,
            provider,
            channel_id,
            reason,
            cleanup_policy,
            approved,
        ))
    }

    fn stop_runtime_turn_preserving_watcher<'a>(
        &'a self,
        provider_name: Option<&'a str>,
        channel_id: Option<u64>,
        tmux_name: Option<&'a str>,
        stop_source: &'static str,
    ) -> BoxFuture<'a, &'static str> {
        let stop = status::stop_runtime_turn_preserving_watcher;
        let stop = stop(
            Some(self),
            provider_name,
            channel_id,
            tmux_name,
            stop_source,
        );
        Box::pin(async move { stop.await.cleanup_path })
    }

    fn snapshot_pending_queue_state<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<PendingQueueSnapshot>> {
        let snapshot = status::snapshot_pending_queue_state;
        Box::pin(snapshot(self, provider_name, channel_id))
    }

    fn nameless_runtime_teardown<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        caller: &'a str,
    ) -> BoxFuture<'a, Option<Arc<SharedData>>> {
        let gate = host_teardown_gate::nameless_runtime_teardown;
        Box::pin(gate(self, provider, channel_id, caller))
    }

    fn idle_runtime<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        project_token_hash: Option<&'a str>,
    ) -> BoxFuture<'a, Option<Arc<SharedData>>> {
        Box::pin(host_teardown_gate::idle_runtime(
            self,
            provider,
            channel_id,
            project_token_hash,
        ))
    }

    fn runtime_target_holds<'a>(
        shared: &'a SharedData,
        channel_id: ChannelId,
        approved: Option<&'a str>,
    ) -> BoxFuture<'a, bool> {
        let holds = host_teardown_gate::runtime_target_holds;
        Box::pin(holds(shared, channel_id, approved))
    }
}

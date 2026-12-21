//! The registry's side of the KE turn-stop port: each call runs the registry's own stop,
//! lookup or host guard unchanged.

use crate::db::dispatched_sessions::termination::KillExecution;
use std::sync::Arc;

use futures::future::BoxFuture;
use poise::serenity_prelude::ChannelId;

use super::ProviderChannelStop;
use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::discord::health::health_port::{
    PendingQueueView, RuntimeTurnStopResult, TurnStopJudgement, TurnStopPort,
};
use crate::services::discord::health::{self, HealthRegistry, PendingQueueSnapshot};
use crate::services::discord::{
    SharedData, clear_inflight_state, host_teardown_gate, record_turn_stop_tombstone,
};
use crate::services::provider::ProviderKind;

impl TurnStopJudgement for ProviderChannelStop {
    fn host_refused(&self) -> bool {
        ProviderChannelStop::host_refused(self)
    }

    fn unobserved_reason(&self) -> Option<&'static str> {
        ProviderChannelStop::unobserved_reason(self)
    }

    fn session(&self) -> Option<String> {
        ProviderChannelStop::session(self)
    }
}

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
        Box::pin(health::judge_provider_channel_stop(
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
        Box::pin(health::stop_judged_provider_channel(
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
        let stop = health::stop_channel_runtime;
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
        let stop = health::stop_runtime_turn_preserving_watcher;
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
        let snapshot = health::snapshot_pending_queue_state;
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

    fn runtime_target_holds<'a>(
        shared: &'a SharedData,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        approved: Option<&'a str>,
    ) -> BoxFuture<'a, bool> {
        let holds = host_teardown_gate::runtime_target_holds;
        Box::pin(holds(shared, provider, channel_id, approved))
    }

    fn record_stop_tombstone<'a>(
        channel_id: ChannelId,
        tmux_session_name: Option<&'a str>,
        reason: &'a str,
    ) -> BoxFuture<'a, ()> {
        Box::pin(record_turn_stop_tombstone(
            channel_id,
            tmux_session_name,
            reason,
        ))
    }

    fn clear_inflight_by_channel(provider: &ProviderKind, channel_id: ChannelId) -> bool {
        !crate::services::tui_o::cutover::owns_output(channel_id.get())
            && clear_inflight_state(provider, channel_id.get())
    }
}

use crate::db::dispatched_sessions::termination::KillExecution;
use std::sync::Arc;

use futures::future::BoxFuture;
use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use crate::db::dispatched_sessions::hosted_execution::HostedLookup;
use crate::domain::tmux_cleanup::TmuxCleanupPolicy;
use crate::services::provider::ProviderKind;
use crate::services::session_host::ChannelTeardown;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeTurnStopResult {
    pub lifecycle_path: &'static str,
    pub had_active_turn: bool,
    pub queue_depth: usize,
    pub inflight: InflightDisposition,
    pub termination_recorded: bool,
    pub mailbox_foreground_free: bool,
}

impl RuntimeTurnStopResult {
    pub fn native_preserved(
        path: &'static str,
        queue_depth: usize,
        mailbox_foreground_free: bool,
    ) -> Self {
        Self {
            lifecycle_path: path,
            had_active_turn: true,
            queue_depth,
            inflight: InflightDisposition::PreservedByNativeStop,
            termination_recorded: false,
            mailbox_foreground_free,
        }
    }

    pub fn preserved_by_host_guard(queue_depth: usize) -> Self {
        Self {
            lifecycle_path: "host-guard-preserved",
            had_active_turn: true,
            queue_depth,
            inflight: InflightDisposition::PreservedByHostGuard,
            termination_recorded: false,
            mailbox_foreground_free: false,
        }
    }

    pub fn token_superseded(queue_depth: usize, termination_recorded: bool) -> Self {
        Self {
            lifecycle_path: TOKEN_SUPERSEDED_PATH,
            inflight: InflightDisposition::NotNeeded,
            termination_recorded,
            ..Self::preserved_by_host_guard(queue_depth)
        }
    }

    pub fn finish_unobserved(queue_depth: usize) -> Self {
        Self {
            lifecycle_path: FINISH_UNOBSERVED_PATH,
            inflight: InflightDisposition::PreservedByHostGuard,
            ..Self::preserved_by_host_guard(queue_depth)
        }
    }
}

pub const TOKEN_SUPERSEDED_PATH: &str = "token-superseded";
pub const FINISH_UNOBSERVED_PATH: &str = "finish-unobserved";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InflightDisposition {
    Cleared,
    NotNeeded,
    PreservedByHostGuard,
    PreservedByNativeStop,
}

impl InflightDisposition {
    pub fn cleared_if(cleared: bool) -> Self {
        if cleared {
            Self::Cleared
        } else {
            Self::NotNeeded
        }
    }
}

pub trait PendingQueueView {
    fn queue_depth(&self) -> usize;
    fn disk_present(&self) -> Option<bool>;
    fn message_ids(&self) -> &[u64];
}

pub trait TurnStopJudgement {
    fn host_refused(&self) -> bool;
    fn unobserved_reason(&self) -> Option<&'static str>;
    fn session(&self) -> Option<String>;
}

pub trait TurnStopPort: Send + Sync {
    type Shared: Send + Sync;
    type Judged: TurnStopJudgement + Send;
    type Snapshot: PendingQueueView + Send;

    fn judge_provider_channel_stop<'a>(
        &'a self,
        provider_name: &'a str,
        channel: ChannelId,
    ) -> BoxFuture<'a, Self::Judged>;

    fn stop_judged_provider_channel<'a>(
        &'a self,
        judged: Self::Judged,
        reason: &'a str,
        cleanup_policy: TmuxCleanupPolicy,
    ) -> BoxFuture<'a, Option<RuntimeTurnStopResult>>;

    fn stop_channel_runtime<'a>(
        &'a self,
        shared: &'a Arc<Self::Shared>,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        reason: &'a str,
        cleanup_policy: TmuxCleanupPolicy,
        approved: (Option<Option<&'a str>>, Option<&'a KillExecution>),
    ) -> BoxFuture<'a, RuntimeTurnStopResult>;

    fn stop_runtime_turn_preserving_watcher<'a>(
        &'a self,
        provider_name: Option<&'a str>,
        channel_id: Option<u64>,
        tmux_name: Option<&'a str>,
        stop_source: &'static str,
    ) -> BoxFuture<'a, &'static str>;

    fn resolve_tmux_session_for_cancel<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<String>>;

    fn snapshot_pending_queue_state<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<Self::Snapshot>>;

    fn guard_tmux_name<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Result<(Option<String>, bool), String>>;

    fn runtime_teardown<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        tmux_name: &'a str,
        explicit_key: Option<&'a str>,
        caller: &'a str,
    ) -> BoxFuture<'a, (ChannelTeardown, Option<Arc<Self::Shared>>)>;

    fn nameless_runtime_teardown<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        caller: &'a str,
    ) -> BoxFuture<'a, Option<Arc<Self::Shared>>>;

    fn runtime_target_holds<'a>(
        shared: &'a Self::Shared,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        approved: Option<&'a str>,
    ) -> BoxFuture<'a, bool>;

    fn row_gate<'a>(
        pool: &'a PgPool,
        stored_provider: Option<&'a str>,
        channel_id: u64,
        session_key: &'a str,
        tmux_name: &'a str,
        caller: &'a str,
    ) -> BoxFuture<'a, (ChannelTeardown, HostedLookup)>;

    fn backfill_inflight_after_guard(provider: &ProviderKind, channel_id: ChannelId);

    fn record_stop_tombstone<'a>(
        channel_id: ChannelId,
        tmux_session_name: Option<&'a str>,
        reason: &'a str,
    ) -> BoxFuture<'a, ()>;

    fn clear_inflight_by_channel(provider: &ProviderKind, channel_id: ChannelId) -> bool;
}

impl<T: TurnStopPort> TurnStopPort for Arc<T> {
    type Shared = <T as TurnStopPort>::Shared;
    type Judged = <T as TurnStopPort>::Judged;
    type Snapshot = <T as TurnStopPort>::Snapshot;

    fn judge_provider_channel_stop<'a>(
        &'a self,
        provider_name: &'a str,
        channel: ChannelId,
    ) -> BoxFuture<'a, Self::Judged> {
        (**self).judge_provider_channel_stop(provider_name, channel)
    }

    fn stop_judged_provider_channel<'a>(
        &'a self,
        judged: Self::Judged,
        reason: &'a str,
        cleanup_policy: TmuxCleanupPolicy,
    ) -> BoxFuture<'a, Option<RuntimeTurnStopResult>> {
        (**self).stop_judged_provider_channel(judged, reason, cleanup_policy)
    }

    fn stop_channel_runtime<'a>(
        &'a self,
        shared: &'a Arc<Self::Shared>,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        reason: &'a str,
        cleanup_policy: TmuxCleanupPolicy,
        approved: (Option<Option<&'a str>>, Option<&'a KillExecution>),
    ) -> BoxFuture<'a, RuntimeTurnStopResult> {
        let policy = cleanup_policy;
        (**self).stop_channel_runtime(shared, provider, channel_id, reason, policy, approved)
    }

    fn stop_runtime_turn_preserving_watcher<'a>(
        &'a self,
        provider_name: Option<&'a str>,
        channel_id: Option<u64>,
        tmux_name: Option<&'a str>,
        stop_source: &'static str,
    ) -> BoxFuture<'a, &'static str> {
        let (provider, channel, tmux) = (provider_name, channel_id, tmux_name);
        (**self).stop_runtime_turn_preserving_watcher(provider, channel, tmux, stop_source)
    }

    fn resolve_tmux_session_for_cancel<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<String>> {
        (**self).resolve_tmux_session_for_cancel(provider_name, channel_id)
    }

    fn snapshot_pending_queue_state<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<Self::Snapshot>> {
        (**self).snapshot_pending_queue_state(provider_name, channel_id)
    }

    fn guard_tmux_name<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Result<(Option<String>, bool), String>> {
        (**self).guard_tmux_name(provider, channel_id)
    }

    fn runtime_teardown<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        tmux_name: &'a str,
        explicit_key: Option<&'a str>,
        caller: &'a str,
    ) -> BoxFuture<'a, (ChannelTeardown, Option<Arc<Self::Shared>>)> {
        (**self).runtime_teardown(provider, channel_id, tmux_name, explicit_key, caller)
    }

    fn nameless_runtime_teardown<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        caller: &'a str,
    ) -> BoxFuture<'a, Option<Arc<Self::Shared>>> {
        (**self).nameless_runtime_teardown(provider, channel_id, caller)
    }

    fn runtime_target_holds<'a>(
        shared: &'a Self::Shared,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        approved: Option<&'a str>,
    ) -> BoxFuture<'a, bool> {
        <T as TurnStopPort>::runtime_target_holds(shared, provider, channel_id, approved)
    }

    fn row_gate<'a>(
        pool: &'a PgPool,
        stored_provider: Option<&'a str>,
        channel_id: u64,
        session_key: &'a str,
        tmux_name: &'a str,
        caller: &'a str,
    ) -> BoxFuture<'a, (ChannelTeardown, HostedLookup)> {
        <T as TurnStopPort>::row_gate(
            pool,
            stored_provider,
            channel_id,
            session_key,
            tmux_name,
            caller,
        )
    }

    fn backfill_inflight_after_guard(provider: &ProviderKind, channel_id: ChannelId) {
        <T as TurnStopPort>::backfill_inflight_after_guard(provider, channel_id)
    }

    fn record_stop_tombstone<'a>(
        channel_id: ChannelId,
        tmux_session_name: Option<&'a str>,
        reason: &'a str,
    ) -> BoxFuture<'a, ()> {
        <T as TurnStopPort>::record_stop_tombstone(channel_id, tmux_session_name, reason)
    }

    fn clear_inflight_by_channel(provider: &ProviderKind, channel_id: ChannelId) -> bool {
        <T as TurnStopPort>::clear_inflight_by_channel(provider, channel_id)
    }
}

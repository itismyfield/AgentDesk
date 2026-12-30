use crate::domain::ids::ChannelId;
use futures::future::BoxFuture;

use crate::domain::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxHandle;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FinishCancelledMailboxResult {
    pub cleared_active_turn: bool,
    pub global_active_decremented: bool,
    pub has_pending_queue: bool,
    pub runtime_session_cleared: bool,
}

pub trait QueueCancelPort: Send + Sync {
    fn schedule_pending_queue_drain_after_cancel<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
        reason: &'static str,
    ) -> BoxFuture<'a, Option<usize>>;

    fn finish_cancelled_provider_channel_mailbox<'a>(
        registry: Option<&'a Self>,
        provider_name: Option<&'a str>,
        channel_id: Option<u64>,
        stop_source: &'static str,
        expected_actor: Option<&'a ChannelMailboxHandle>,
    ) -> BoxFuture<'a, FinishCancelledMailboxResult>
    where
        Self: Sized;

    fn channel_token_hash<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<String>>;

    fn run_hosted_cancel<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel: u64,
        until: Option<std::time::Instant>,
    ) -> BoxFuture<'a, Option<serde_json::Value>>;
}

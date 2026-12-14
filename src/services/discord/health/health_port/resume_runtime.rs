use std::sync::Arc;

use futures::future::BoxFuture;
use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use crate::services::provider::ProviderKind;

#[cfg(unix)]
pub struct HostedResumeResult {
    pub native: String,
    pub cwd: String,
    pub auto_selected: bool,
}

#[cfg(unix)]
#[derive(Debug)]
pub enum HostedResumeError {
    ActiveTurn,
    TransitionBusy,
    NoPreviousSession,
    MissingCwd,
    TargetTranscriptMissing(String),
    BackgroundSession(String),
    HostUnsupported(String),
    Database(String),
    Filesystem(String),
}

#[cfg(unix)]
#[derive(Clone)]
pub struct HostedResumeRequest {
    pub row_id: i64,
    pub key: String,
    pub provider: ProviderKind,
    pub channel: ChannelId,
    pub endpoint_key: String,
    pub execution_node: String,
    pub current_cwd: Option<String>,
    pub current_session: Option<String>,
    pub requested_id: Option<String>,
    pub requested_cwd: Option<String>,
}

#[cfg(unix)]
pub type HostedResumeFuture<'a> = BoxFuture<'a, Result<HostedResumeResult, HostedResumeError>>;

pub trait ResumeRuntimePort: Send + Sync {
    type Runtime: Send + Sync;
    type TransitionGuard: Send + 'static;

    fn resume_runtime_for_channel<'a>(
        &'a self,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, Option<Arc<Self::Runtime>>>;

    fn channel_has_active_turn<'a>(
        &'a self,
        provider_name: &'a str,
        channel_id: ChannelId,
    ) -> BoxFuture<'a, bool>;

    fn session_transition_completion(
        shared: &Arc<Self::Runtime>,
        channel_id: ChannelId,
    ) -> impl Send + '_;

    fn acquire_session_transition(
        shared: &Self::Runtime,
        channel_id: ChannelId,
    ) -> BoxFuture<'_, Option<Self::TransitionGuard>>;

    #[cfg(unix)]
    fn resume_hosted(
        shared: &Arc<Self::Runtime>,
        request: HostedResumeRequest,
        transition: tokio::sync::OwnedMutexGuard<()>,
    ) -> HostedResumeFuture<'_>;

    fn retain_resume_runtime_owner_before_teardown(
        shared: &Self::Runtime,
        channel_id: ChannelId,
        tmux_session_name: &str,
    ) -> bool;

    fn clear_resume_runtime_owner_after_death(shared: &Self::Runtime, tmux_session_name: &str);

    fn rebind_channel_provider_session<'a>(
        shared: &'a Self::Runtime,
        provider: &'a ProviderKind,
        channel_id: ChannelId,
        cwd: &'a str,
        session_id: &'a str,
        tmux_session_name: &'a str,
        retain_runtime_owner: bool,
    ) -> BoxFuture<'a, ()>;
}

type HostRefusalCheck = for<'a> fn(
    &'a PgPool,
    Option<&'a ProviderKind>,
    Option<ChannelId>,
    &'a str,
    &'a str,
) -> BoxFuture<'a, Option<String>>;

pub struct ResumePorts<'a, R> {
    pub registry: Option<&'a R>,
    pub host_refusal: HostRefusalCheck,
}

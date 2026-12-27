#[cfg(unix)]
use std::collections::HashSet;
use std::future::Future;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use poise::serenity_prelude::{self as serenity, ChannelId};

#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::HostedObservation;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::cluster::intake_turn::IntakeRequest;
#[cfg(unix)]
use crate::services::discord::recovery_engine::hosted_attach::HostedSourceAttach;
#[cfg(unix)]
use crate::services::session_host::HostedExecutionReader;
#[cfg(unix)]
use crate::services::tui_prompt_dedupe::TuiRuntimeBinding;

use crate::domain::provider::ProviderKind;
use crate::services::turn_orchestrator::Intervention;

use super::super::SharedData;

pub type PromoteBlockedFuture<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

pub type PortFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[cfg(unix)]
type AgyCompact = for<'a> fn(
    &'a serenity::Context,
    &'a Arc<SharedData>,
    &'a str,
    ChannelId,
    &'a serenity::User,
) -> PortFuture<
    'a,
    Result<
        crate::services::turn_orchestrator::HeadlessTurnStartOutcome,
        crate::services::turn_orchestrator::HeadlessTurnStartError,
    >,
>;

#[cfg(unix)]
type AttachRestartedHostedSource = for<'a> fn(
    &'a sqlx::PgPool,
    &'a HostedObservation,
    u64,
    &'a (dyn HostedExecutionReader + Sync),
) -> PortFuture<'a, HostedSourceAttach>;

#[derive(Clone, Copy)]
pub struct RouterPorts {
    #[cfg(unix)]
    pub agy_compact: AgyCompact,
    #[cfg(unix)]
    pub open_conversation: AgyCompact,
    #[cfg(unix)]
    pub owner_wake: fn(&Arc<SharedData>, ChannelId),
    pub promote_readiness_blocked:
        for<'a> fn(&'a Arc<SharedData>, &'a ProviderKind, ChannelId) -> PromoteBlockedFuture<'a>,
    pub owned_original: fn(&IntakeRequest, bool, PendingUploads, bool) -> Intervention,
    #[cfg(unix)]
    pub attach_restarted_hosted_source: AttachRestartedHostedSource,
    #[cfg(unix)]
    pub rehydrate_codex_rollout: fn(&str, &Path, Option<String>) -> Option<TuiRuntimeBinding>,
    #[cfg(unix)]
    pub other_session_claimed_claude_transcripts: fn(&Arc<SharedData>, &str) -> HashSet<PathBuf>,
    #[cfg(unix)]
    pub resolve_rehydrated_claude_channel: fn(&str) -> Option<u64>,
    #[cfg(unix)]
    pub claude_tui_launch_context: fn(&str) -> Option<(PathBuf, std::time::SystemTime)>,
    #[cfg(unix)]
    pub owner_start_session_key: for<'a> fn(
        &'a Arc<SharedData>,
        ChannelId,
        &'a serde_json::Value,
    ) -> PortFuture<'a, Option<String>>,
}

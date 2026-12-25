#[cfg(unix)]
use std::collections::HashSet;
use std::future::Future;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use poise::serenity_prelude::{self as serenity, ChannelId, UserId};

#[cfg(unix)]
use crate::db::dispatched_sessions::hosted_execution::HostedObservation;
use crate::services::cluster::attachment_transfer::uploads::PendingUploads;
use crate::services::cluster::intake_turn::{IntakeExecution, IntakeRequest};
#[cfg(unix)]
use crate::services::discord::recovery_engine::herdr_attach::HerdrSourceAttach;
#[cfg(unix)]
use crate::services::session_host::HerdrExecutionReader;
#[cfg(unix)]
use crate::services::tui_prompt_dedupe::TuiRuntimeBinding;

use crate::services::discord::queue_io::transport::IntakeDeps;
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::{DispatchLease, Intervention};

use super::super::{Error, SharedData};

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
type AttachRestartedHerdrSource = for<'a> fn(
    &'a sqlx::PgPool,
    &'a HostedObservation,
    u64,
    &'a (dyn HerdrExecutionReader + Sync),
) -> PortFuture<'a, HerdrSourceAttach>;

type QueuedParentWatch =
    fn(&Arc<SharedData>, &Arc<serenity::Http>, ProviderKind, (ChannelId, serenity::MessageId));

pub struct QueuedAdmission<'a> {
    pub provider: ProviderKind,
    pub channel_id: ChannelId,
    pub intervention: &'a Intervention,
    pub request_owner: UserId,
    pub request_owner_name: String,
    pub defer_watcher_resume: bool,
    pub wait_for_completion: bool,
    pub dispatch_lease: Option<Arc<DispatchLease>>,
}

pub enum QueuedRun {
    NotAdmitted,
    RejectedRestore,
    Finished(Result<IntakeExecution, Error>),
}

#[derive(Clone, Copy)]
pub struct RouterPorts {
    #[cfg(unix)]
    pub agy_compact: AgyCompact,
    #[cfg(unix)]
    pub owner_wake: fn(&Arc<SharedData>, ChannelId),
    pub promote_readiness_blocked:
        for<'a> fn(&'a Arc<SharedData>, &'a ProviderKind, ChannelId) -> PromoteBlockedFuture<'a>,
    pub admit_and_finish_queued: for<'a> fn(
        &'a IntakeDeps<'a>,
        QueuedAdmission<'a>,
        PortFuture<'a, ()>,
    ) -> PortFuture<'a, QueuedRun>,
    pub watch_queued_parent: QueuedParentWatch,
    pub owned_original: fn(&IntakeRequest, bool, PendingUploads, bool) -> Intervention,
    #[cfg(unix)]
    pub attach_restarted_herdr_source: AttachRestartedHerdrSource,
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

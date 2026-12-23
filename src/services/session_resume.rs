//! Shared HTTP/Discord resume: verify the Claude transcript's worktree before any mutation.
//! Commit the binding before teardown, then mirror it into the channel runtime.

use axum::{
    Json,
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;

use crate::db::dispatched_sessions::hosted_execution::external;
use crate::db::dispatched_sessions::{
    SessionRebindContext, load_session_rebind_context_pg, termination::load_force_kill_session_pg,
};
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::discord::health::health_port::{ResumePorts, ResumeRuntimePort, TurnStopPort};
use crate::services::provider::ProviderKind;
use crate::services::session_host::EXTERNAL_OWNED;
use poise::serenity_prelude::ChannelId;

mod background;
pub mod catalog;

mod errors;

const RESUME_CRITICAL_SECTION_WARN_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

struct ResumeCriticalSectionWatchdog(tokio::task::JoinHandle<()>);

impl Drop for ResumeCriticalSectionWatchdog {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn start_resume_critical_section_watchdog(
    channel_id: ChannelId,
    provider: &ProviderKind,
    warn_after: std::time::Duration,
) -> ResumeCriticalSectionWatchdog {
    let provider = provider.as_str().to_string();
    ResumeCriticalSectionWatchdog(tokio::spawn(async move {
        tokio::time::sleep(warn_after).await;
        crate::services::observability::metrics::record_resume_critical_section_overrun(
            channel_id.get(),
            &provider,
        );
        tracing::warn!(
            channel_id = channel_id.get(),
            provider,
            threshold_secs = warn_after.as_secs(),
            "resume channel transition critical section exceeded its observation threshold"
        );
    }))
}

/// Request body for `POST /api/sessions/{session_key}/resume-previous`.
///
/// Both fields optional: supply `session_id` (+ optional `cwd`) to force a
/// specific rebind; omit both to auto-select the channel's most recent prior
/// provider session.
#[derive(Debug, Default, Clone, Deserialize)]
pub struct ResumePreviousOptions {
    /// Target provider session id to resume. When omitted, the previous session
    /// is auto-selected from the workspace's transcripts.
    #[serde(default)]
    pub session_id: Option<String>,
    /// Target working directory (worktree) the resumed session lives in. When
    /// omitted with an explicit Claude `session_id`, the transcript's worktree is used.
    #[serde(default)]
    pub cwd: Option<String>,
}

/// Successful rebind result — returned to the HTTP caller and rendered into the
/// slash-command reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeRuntimeBindingClearOutcome {
    Cleared { tmux_session: String },
    AlreadyAbsent { tmux_session: String },
    RetainedLive { tmux_session: String },
}

impl ResumeRuntimeBindingClearOutcome {
    fn status(&self) -> &'static str {
        match self {
            Self::Cleared { .. } => "cleared",
            Self::AlreadyAbsent { .. } => "already_absent",
            Self::RetainedLive { .. } => "retained_live",
        }
    }

    fn tmux_session(&self) -> &str {
        match self {
            Self::Cleared { tmux_session }
            | Self::AlreadyAbsent { tmux_session }
            | Self::RetainedLive { tmux_session } => tmux_session,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResumeRebindOutcome {
    pub target_session_id: String,
    pub target_cwd: String,
    pub(crate) previous_session_id: Option<String>,
    pub(crate) previous_cwd: Option<String>,
    pub(crate) tmux_killed: bool,
    pub lifecycle_path: &'static str,
    pub runtime_binding_clear: ResumeRuntimeBindingClearOutcome,
    pub in_memory_rebound: bool,
    /// `true` when the target was auto-selected (no explicit `session_id`).
    pub auto_selected: bool,
}

/// Failure modes, each mapping to a distinct HTTP status.
#[derive(Debug)]
pub enum ResumeRebindError {
    /// No `sessions` row exists for the given `session_key`.
    SessionNotFound,
    /// The channel has an in-flight dispatch or active turn; rebinding now would
    /// leave the running process writing to the old transcript.
    ActiveTurn,
    /// Another intake/resume transition held the channel lock beyond the bounded
    /// acquisition window. The caller may retry without partial mutation.
    TransitionBusy,
    /// Auto mode found no prior provider session to resume.
    NoPreviousSession,
    /// Explicit `session_id` given but no `cwd` is known (row has no `cwd` and
    /// none was supplied).
    MissingCwd,
    /// The requested Claude transcript cannot be located at the target cwd.
    TargetTranscriptMissing(String),
    /// The target runs as a Claude Code background session, which a launch here would fight.
    BackgroundSession(String),
    /// The host guard keeps the session (Herdr, unknown or conflicting host evidence).
    HostUnsupported(String),
    Database(String),
    Filesystem(String),
}

impl ResumeRebindOutcome {
    pub(crate) fn into_response(self, session_key: &str) -> (StatusCode, Json<serde_json::Value>) {
        (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "session_key": session_key,
                "target_session_id": self.target_session_id,
                "target_cwd": self.target_cwd,
                "previous_session_id": self.previous_session_id,
                "previous_cwd": self.previous_cwd,
                "tmux_killed": self.tmux_killed,
                "lifecycle_path": self.lifecycle_path,
                "runtime_binding_clear": {
                    "status": self.runtime_binding_clear.status(),
                    "tmux_session": self.runtime_binding_clear.tmux_session(),
                },
                "in_memory_rebound": self.in_memory_rebound,
                "auto_selected": self.auto_selected,
            })),
        )
    }
}

/// Shared entry point for the HTTP route and the `/resume` slash command: load
/// the owning node, forward cross-node when this node is not the owner (so a
/// gateway node never mutates a session it does not run — S1), and otherwise
/// run the local rebind. HTTP callers pass the incoming headers so forwarded
/// requests are fenced against both the expected and current database owner;
/// in-process callers pass `None` and can originate (but never receive) forwarding.
pub async fn dispatch_resume_previous<R: ResumeRuntimePort + TurnStopPort>(
    pool: &PgPool,
    ports: ResumePorts<'_, R>,
    forward_context: &crate::services::session_forwarding::ForwardCallerContext,
    request_headers: Option<&HeaderMap>,
    session_key: &str,
    opts: &ResumePreviousOptions,
) -> (StatusCode, Json<serde_json::Value>) {
    let Some(tmux_name) = tmux_name_from_session_key(session_key) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "invalid session_key format — expected legacy host:tmux or namespaced provider/token/host:tmux"
            })),
        );
    };

    // Resolve the runtime channel + owning node exactly like force-kill so
    // cross-node requests forward to the owner instead of rebinding a row this
    // node does not run.
    let (current_key, session) = match load_force_kill_session_pg(pool, session_key).await {
        Ok(Some(selected)) => selected,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"error": "session not found"})),
            );
        }
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": error})),
            );
        }
    };
    // An alias names the row; the rebind and its teardown follow the row's current primary.
    let session_key = current_key.as_str();
    let tmux_name = tmux_name_from_session_key(session_key).unwrap_or(tmux_name);
    let (_active_dispatch_id, _agent_id, runtime_channel_id, session_provider, owner_instance_id) =
        session;

    let is_forwarded =
        request_headers.is_some_and(crate::services::session_forwarding::is_forwarded_request);
    if let Some(headers) = request_headers
        && let Err(response) = crate::services::session_forwarding::enforce_receiver_fence(
            headers,
            owner_instance_id.as_deref(),
            forward_context.cluster_instance_id.as_deref(),
        )
    {
        return response;
    }
    if !is_forwarded {
        match crate::services::session_forwarding::resolve_forward_target(
            forward_context,
            owner_instance_id.as_deref(),
            pool,
        )
        .await
        {
            crate::services::session_forwarding::ForwardResolution::Local => {}
            crate::services::session_forwarding::ForwardResolution::Forward(target) => {
                return crate::services::session_forwarding::forward_resume_previous(
                    forward_context,
                    &target,
                    session_key,
                    opts.session_id.as_deref(),
                    opts.cwd.as_deref(),
                )
                .await;
            }
            crate::services::session_forwarding::ForwardResolution::Unavailable {
                status,
                body,
            } => {
                return (status, Json(body));
            }
        }
    }

    let provider = crate::services::provider::session_source::session_provider(
        session_provider.as_deref(),
        Some(session_key),
        &tmux_name,
    );
    let channel_id = runtime_channel_id
        .as_deref()
        .and_then(|id| id.parse::<u64>().ok())
        .map(ChannelId::new);

    match perform_resume_rebind(
        pool,
        ports,
        session_key,
        provider,
        channel_id,
        &tmux_name,
        opts,
    )
    .await
    {
        Ok(outcome) => outcome.into_response(session_key),
        Err(error) => error.into_response(),
    }
}

/// Core rebind logic shared by the HTTP route and the slash command. Callers
/// resolve `provider` / `channel_id` (and do any forwarding) first, then hand
/// off here. `provider` is `None` only for unparseable session keys — in that
/// case tmux teardown and the in-memory mirror are skipped but the DB rebind
/// still runs.
pub async fn perform_resume_rebind<R: ResumeRuntimePort + TurnStopPort>(
    pool: &PgPool,
    ports: ResumePorts<'_, R>,
    session_key: &str,
    provider: Option<ProviderKind>,
    channel_id: Option<ChannelId>,
    tmux_name: &str,
    opts: &ResumePreviousOptions,
) -> Result<ResumeRebindOutcome, ResumeRebindError> {
    let registry = ports.registry;
    let resume_runtime = if let (Some(registry), Some(provider), Some(channel_id)) =
        (registry, provider.as_ref(), channel_id)
    {
        registry
            .resume_runtime_for_channel(provider, channel_id)
            .await
    } else {
        None
    };
    let _completion = resume_runtime
        .as_ref()
        .zip(channel_id)
        .map(|(shared, channel)| R::session_transition_completion(shared, channel));
    let _transition_guard = match resume_runtime.as_deref().zip(channel_id) {
        Some((shared, channel_id)) => Some(
            R::acquire_session_transition(shared, channel_id)
                .await
                .ok_or(ResumeRebindError::TransitionBusy)?,
        ),
        None => None,
    };
    // Keep the guard through the conservatively-biased pane probe below. Releasing
    // it earlier would let intake claim the channel from the old runtime snapshot
    // while `/resume` is still deciding whether that runtime must be kept. The
    // critical section deliberately has no cancelling timeout: after the durable
    // DB rebind commits, cancelling before teardown, the pane decision, and the
    // in-memory mirror complete would expose a mixed binding. Observe overruns
    // instead, while preserving the transition atomically through completion.
    let _critical_section_watchdog = match channel_id.zip(provider.as_ref()) {
        Some((channel_id, provider)) if _transition_guard.is_some() => {
            Some(start_resume_critical_section_watchdog(
                channel_id,
                provider,
                RESUME_CRITICAL_SECTION_WARN_AFTER,
            ))
        }
        _ => None,
    };

    let Some(SessionRebindContext {
        resolved_session_key: _,
        session_id: row_id,
        active_dispatch_id,
        cwd: current_cwd,
        claude_session_id: current_session_id,
    }) = load_session_rebind_context_pg(pool, session_key)
        .await
        .map_err(ResumeRebindError::Database)?
    else {
        return Err(ResumeRebindError::SessionNotFound);
    };

    if let Some(channel) = channel_id
        && external::thread_is_external_pg(pool, &channel.to_string())
            .await
            .map_err(|error| ResumeRebindError::Database(error.to_string()))?
    {
        return Err(ResumeRebindError::HostUnsupported(EXTERNAL_OWNED.into()));
    }

    // Guard 1: an attached dispatch owns this session's lifecycle.
    if active_dispatch_id.is_some() {
        return Err(ResumeRebindError::ActiveTurn);
    }
    // Guard 2: a live interactive turn (no dispatch) is still writing output.
    if let (Some(registry), Some(provider), Some(channel_id)) =
        (registry, provider.as_ref(), channel_id)
        && registry
            .channel_has_active_turn(provider.as_str(), channel_id)
            .await
    {
        return Err(ResumeRebindError::ActiveTurn);
    }

    // A Herdr-configured channel, then the stored rows, are judged before the target lookup, which
    // may copy a transcript into the active home, and before any binding or teardown change.
    if let Some(channel) = channel_id {
        // The key in hand finds the row, a legacy key included.
        use crate::services::session_host::host_decision::host_decision_for_key;
        let channel = channel.get();
        let decided =
            host_decision_for_key(Some(pool), session_key, provider.as_ref(), channel).await;
        #[cfg(unix)]
        if let crate::services::session_host::host_decision::HostDecision::Hosted {
            endpoint_key,
            execution_node,
        } = &decided
        {
            use crate::services::discord::health::health_port::HostedResumeRequest;
            let refusal = || {
                ResumeRebindError::HostUnsupported(
                    "the Herdr session has no verified local runtime owner".into(),
                )
            };
            let shared = resume_runtime.as_ref().ok_or_else(refusal)?;
            let provider = provider.clone().ok_or_else(refusal)?;
            let transition = _transition_guard.ok_or_else(refusal)?;
            let lifecycle_path = match provider {
                ProviderKind::Antigravity => "agy-rebound",
                _ => "herdr-retired",
            };
            let request = HostedResumeRequest {
                row_id,
                key: session_key.to_owned(),
                provider,
                channel: ChannelId::new(channel),
                endpoint_key: endpoint_key.clone(),
                execution_node: execution_node.clone(),
                current_cwd: current_cwd.clone(),
                current_session: current_session_id.clone(),
                requested_id: opts.session_id.clone(),
                requested_cwd: opts.cwd.clone(),
            };
            let result = R::resume_hosted(shared, request, transition).await?;
            return Ok(ResumeRebindOutcome {
                target_session_id: result.native,
                target_cwd: result.cwd,
                previous_session_id: current_session_id,
                previous_cwd: current_cwd,
                tmux_killed: false,
                lifecycle_path,
                runtime_binding_clear: ResumeRuntimeBindingClearOutcome::AlreadyAbsent {
                    tmux_session: tmux_name.to_owned(),
                },
                in_memory_rebound: true,
                auto_selected: result.auto_selected,
            });
        }
    }
    Err(ResumeRebindError::HostUnsupported(
        "no verified hosting adapter".into(),
    ))
}

#[cfg(unix)]
impl crate::services::discord::health::health_port::HostedResumeRequest {
    pub fn candidate_cwds(&self) -> Vec<std::path::PathBuf> {
        if let Some(cwd) = &self.requested_cwd {
            return vec![std::path::PathBuf::from(cwd)];
        }
        self.current_cwd
            .as_deref()
            .map(catalog::scoped_worktrees)
            .unwrap_or_default()
    }

    pub async fn target_is_background(&self, native: &str, logical: &str) -> bool {
        self.provider == ProviderKind::Claude
            && background::listed(native, Some(self.channel.get()), logical).await == Some(true)
    }
}

#[cfg(unix)]
impl From<crate::services::discord::health::health_port::HostedResumeError> for ResumeRebindError {
    fn from(error: crate::services::discord::health::health_port::HostedResumeError) -> Self {
        use crate::services::discord::health::health_port::HostedResumeError as Hosted;
        match error {
            Hosted::ActiveTurn => Self::ActiveTurn,
            Hosted::TransitionBusy => Self::TransitionBusy,
            Hosted::NoPreviousSession => Self::NoPreviousSession,
            Hosted::MissingCwd => Self::MissingCwd,
            Hosted::TargetTranscriptMissing(detail) => Self::TargetTranscriptMissing(detail),
            Hosted::BackgroundSession(native) => Self::BackgroundSession(native),
            Hosted::HostUnsupported(detail) => Self::HostUnsupported(detail),
            Hosted::Database(detail) => Self::Database(detail),
            Hosted::Filesystem(detail) => Self::Filesystem(detail),
        }
    }
}

/// An auto-selected previous-session candidate: the worktree and provider
/// session id to resume.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviousSessionCandidate {
    cwd: String,
    session_id: String,
}

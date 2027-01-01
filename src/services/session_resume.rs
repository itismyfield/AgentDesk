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
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::services::runtime_ports::{ResumePorts, ResumeRuntimePort, TurnStopPort};
use crate::services::session_host::EXTERNAL_OWNED;

use adk_runtime::services::session_resume::background;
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
        tracing::warn!(
            channel_id = channel_id.get(),
            provider,
            threshold_secs = warn_after.as_secs(),
            "resume channel transition critical section exceeded its observation threshold"
        );
    }))
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct ResumePreviousOptions {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
}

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
    pub auto_selected: bool,
}

#[derive(Debug)]
pub enum ResumeRebindError {
    SessionNotFound,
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

impl<R: ResumeRuntimePort + TurnStopPort> ResumePorts<'_, R> {
    pub async fn resume_from_command(
        self,
        pool: &PgPool,
        session_key: &str,
        session_id: Option<String>,
        cwd: Option<String>,
    ) -> serde_json::Value {
        let opts = ResumePreviousOptions { session_id, cwd };
        let forward_context =
            crate::services::session_forwarding::ForwardCallerContext::from_live_globals(Some(
                pool.clone(),
            ));
        let (_, Json(body)) =
            dispatch_resume_previous(pool, self, &forward_context, None, session_key, &opts).await;
        body
    }
}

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
                "command_error": "세션을 식별하지 못했어요. 이 채널에서 대화를 시작한 뒤 다시 시도해 주세요.",
                "error": "invalid session_key format — expected legacy host:tmux or namespaced provider/token/host:tmux"
            })),
        );
    };

    let (current_key, session) = match load_force_kill_session_pg(pool, session_key).await {
        Ok(Some(selected)) => selected,
        Ok(None) => return ResumeRebindError::SessionNotFound.into_response(),
        Err(error) => return ResumeRebindError::Database(error.to_string()).into_response(),
    };
    let session_key = current_key.as_str();
    let tmux_name = tmux_name_from_session_key(session_key).unwrap_or(tmux_name);
    let (_agent_id, runtime_channel_id, session_provider, owner_instance_id) = session;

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
    let provider = crate::services::provider::session_source::session_provider(
        session_provider.as_deref(),
        Some(session_key),
        &tmux_name,
    );
    if let Some(provider) = &provider
        && let Err(reason) = provider.require(crate::domain::provider::ProviderInput::Resume)
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": reason, "command_error": reason})),
        );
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

    if let (Some(registry), Some(provider), Some(channel_id)) =
        (registry, provider.as_ref(), channel_id)
        && registry
            .channel_has_active_turn(provider.as_str(), channel_id)
            .await
    {
        return Err(ResumeRebindError::ActiveTurn);
    }

    if let Some(channel) = channel_id {
        use crate::services::session_host::host_decision::host_decision_for_key;
        let channel = channel.get();
        let decided =
            host_decision_for_key(Some(pool), session_key, provider.as_ref(), channel).await;
        #[cfg(unix)]
        if !matches!(
            decided,
            crate::services::session_host::host_decision::HostDecision::Hold(_)
        ) {
            use crate::services::runtime_ports::HostedResumeRequest;
            use crate::services::session_host::{
                host_decision::HostDecision, thread_host::direct_relay,
            };
            let refusal = || {
                ResumeRebindError::HostUnsupported(
                    "the Hosted session has no verified local runtime owner".into(),
                )
            };
            let shared = resume_runtime.as_ref().ok_or_else(refusal)?;
            let provider = provider.clone().ok_or_else(refusal)?;
            let placement = match decided {
                HostDecision::Hosted {
                    endpoint_key,
                    execution_node,
                } => Some((endpoint_key, execution_node)),
                HostDecision::Unconfigured
                    if opts.session_id.is_none()
                        && opts.cwd.is_none()
                        && direct_relay(channel, &provider) =>
                {
                    None
                }
                _ => return Err(refusal()),
            };
            let transition = _transition_guard.ok_or_else(refusal)?;
            let lifecycle_path = match provider {
                ProviderKind::Antigravity => "agy-rebound",
                _ => "hosted-retired",
            };
            let request = HostedResumeRequest {
                row_id,
                key: session_key.to_owned(),
                provider,
                channel: ChannelId::new(channel),
                placement,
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
impl crate::services::runtime_ports::HostedResumeRequest {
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
            && background::listed(native, Some(self.channel.get()), logical, None).await
                == Some(true)
    }
}

#[cfg(unix)]
impl From<crate::services::runtime_ports::HostedResumeError> for ResumeRebindError {
    fn from(error: crate::services::runtime_ports::HostedResumeError) -> Self {
        use crate::services::runtime_ports::HostedResumeError as Hosted;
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct PreviousSessionCandidate {
    cwd: String,
    session_id: String,
}

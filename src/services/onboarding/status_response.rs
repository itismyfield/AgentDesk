use serde::{Deserialize, Serialize};

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct OnboardingStatusResponse {
    completed: bool,
    agent_count: i64,
    bot_tokens: OnboardingStatusBotTokens,
    bot_providers: OnboardingStatusBotProviders,
    guild_id: Option<String>,
    owner_id: Option<String>,
    agents: Vec<OnboardingStatusAgent>,
    draft_available: bool,
    setup_mode: OnboardingSetupMode,
    resume_state: OnboardingResumeState,
    completion_state: Option<OnboardingCompletionState>,
    partial_apply: bool,
    retry_recommended: bool,
    rerun_policy: OnboardingStatusRerunPolicy,
}

#[derive(Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct OnboardingStatusBotTokens {
    provider: (),
    announce: (),
    notify: (),
    provider2: (),
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct OnboardingStatusBotProviders {
    pub(super) provider: Option<String>,
    pub(super) provider2: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub(super) struct OnboardingStatusAgent {
    pub(super) agent_id: String,
    pub(super) name: Option<String>,
    pub(super) channel_id: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
struct OnboardingStatusRerunPolicy {
    applied: OnboardingRerunPolicy,
    explicit: bool,
    supported: [OnboardingRerunPolicy; 2],
}

impl OnboardingStatusResponse {
    pub(super) fn new(
        completed: bool,
        agent_count: i64,
        bot_providers: OnboardingStatusBotProviders,
        guild_id: Option<String>,
        owner_id: Option<String>,
        agents: Vec<OnboardingStatusAgent>,
        draft: OnboardingStatusDraft,
    ) -> Self {
        let OnboardingStatusDraft {
            completion_state,
            draft_available,
        } = draft;
        Self {
            completed,
            agent_count,
            bot_tokens: OnboardingStatusBotTokens::default(),
            bot_providers,
            guild_id,
            owner_id,
            agents,
            draft_available,
            setup_mode: onboarding_setup_mode(completed),
            resume_state: onboarding_resume_state(draft_available, completion_state.as_ref()),
            partial_apply: completion_state
                .as_ref()
                .is_some_and(|state| state.partial_apply),
            retry_recommended: completion_state
                .as_ref()
                .is_some_and(|state| state.retry_recommended),
            completion_state,
            rerun_policy: OnboardingStatusRerunPolicy {
                applied: OnboardingRerunPolicy::ReuseExisting,
                explicit: false,
                supported: [
                    OnboardingRerunPolicy::ReuseExisting,
                    OnboardingRerunPolicy::ReplaceExisting,
                ],
            },
        }
    }
}

#[derive(Default)]
pub(super) struct OnboardingStatusDraft {
    pub(super) completion_state: Option<OnboardingCompletionState>,
    pub(super) draft_available: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OnboardingSetupMode {
    Fresh,
    Rerun,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum OnboardingResumeState {
    None,
    DraftAvailable,
    PartialApply,
}

pub(super) fn onboarding_setup_mode(completed: bool) -> OnboardingSetupMode {
    if completed {
        OnboardingSetupMode::Rerun
    } else {
        OnboardingSetupMode::Fresh
    }
}

pub(super) fn onboarding_resume_state(
    draft_available: bool,
    completion_state: Option<&OnboardingCompletionState>,
) -> OnboardingResumeState {
    if completion_state
        .map(|state| state.partial_apply)
        .unwrap_or(false)
    {
        OnboardingResumeState::PartialApply
    } else if draft_available {
        OnboardingResumeState::DraftAvailable
    } else {
        OnboardingResumeState::None
    }
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ChannelResolutionKind {
    ProvidedId,
    ExistingChannel,
    CreatedChannel,
    Checkpoint,
}

enum_labels!(
    #[cfg_attr(test, derive(ts_rs::TS))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub(super) enum OnboardingRerunPolicy {
        ReuseExisting => "reuse_existing",
        ReplaceExisting => "replace_existing",
    }
    pub(super) fn as_str(self) -> &'static str
);

impl OnboardingRerunPolicy {
    pub(super) fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|value| !value.is_empty()) {
            None | Some("reuse_existing") => Ok(Self::ReuseExisting),
            Some("replace_existing") => Ok(Self::ReplaceExisting),
            Some(other) => Err(format!("unsupported rerun_policy '{other}'")),
        }
    }
}

enum_labels!(
    #[cfg_attr(test, derive(ts_rs::TS))]
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub(super) enum OnboardingCompletionStage {
        ChannelsResolved => "channels_resolved",
        ArtifactsPersisted => "artifacts_persisted",
        Completed => "completed",
    }
    pub(super) fn as_str(self) -> &'static str
);

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct OnboardingCompletionChannelState {
    pub(super) role_id: String,
    pub(super) requested_channel_name: String,
    pub(super) channel_id: String,
    pub(super) channel_name: String,
    pub(super) created: bool,
    pub(super) resolution: ChannelResolutionKind,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct OnboardingCompletionState {
    pub(super) request_fingerprint: String,
    pub(super) guild_id: String,
    pub(super) provider: String,
    pub(super) rerun_policy: String,
    pub(super) stage: OnboardingCompletionStage,
    pub(super) partial_apply: bool,
    pub(super) retry_recommended: bool,
    pub(super) updated_at_ms: i64,
    pub(super) last_error: Option<String>,
    pub(super) channels: Vec<OnboardingCompletionChannelState>,
}

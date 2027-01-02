use serde::{Deserialize, Serialize};

use super::model::{
    CLAUDE_AUTH_CHECK, CODEX_AUTH_CHECK, CODEX_FALLBACK_CONTEXT_WINDOW, ProviderCapabilities,
    ProviderCompactionAdapter, ProviderDefaultBehavior, ProviderExecutionAdapter, ProviderKind,
    ProviderReadinessAdapter, StreamJsonDialectId,
};

pub const EFFORT_LEVELS: [&str; 6] = ["low", "medium", "high", "xhigh", "max", "ultra"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CuratedModelAlias {
    pub selector: &'static str,
    pub label: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelCatalogSource {
    CuratedAndGatewayCache,
    LocalModelsCache,
    AcpRecordedOptions,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuotaScope {
    PerAuthProfile,
    PerModel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffortSpec {
    pub static_levels: &'static [&'static str],
    pub supports_ultra_probe: bool,
    pub verify_on_model_change: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ChoicePromptSpec {
    pub supports_question_forms: bool,
    pub supports_hosted_session_choices: bool,
    pub folder_trust_covers_repository: bool,
    pub folder_trust_confirm_down: bool,
    pub supports_hook_choice_requests: bool,
    pub first_launch_consent_notice: bool,
}

impl ChoicePromptSpec {
    pub const NONE: Self = Self {
        supports_question_forms: false,
        supports_hosted_session_choices: false,
        folder_trust_covers_repository: false,
        folder_trust_confirm_down: false,
        supports_hook_choice_requests: false,
        first_launch_consent_notice: false,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SessionFile {
    Projects,
    Rollouts,
    Conversations,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TuiSetting {
    LiveTui,
    RelaunchTui,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingMethod {
    Hosted(TuiSetting),
    AcpOption,
}

pub type Feature<T> = Result<T, &'static str>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionFeatures {
    pub transcript: Feature<SessionFile>,
    pub effort: Feature<SettingMethod>,
    pub compact: Feature<ProviderCompactionAdapter>,
    pub resume: Feature<SessionFile>,
    pub fast: Feature<TuiSetting>,
    pub usage: Feature<SessionFile>,
    pub thinking: Feature<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelTiers {
    pub id_prefix: &'static str,
    pub highest_requires_work: bool,
    pub middle: &'static [&'static str],
    pub highest: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillLayout {
    CommandFiles,
    SkillDirs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkillInvocation {
    SkillTool,
    LocalSkillMd,
    SlashInput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchContextFallback {
    AllowLaunchPrevious,
    RestartPairs,
}

pub const CODEX_DEVELOPER_INSTRUCTIONS_SUFFIX: &str = "\n\nThese instructions are authoritative for this turn. Follow them over any generic assistant persona unless the user explicitly asks to inspect or compare them.";

pub fn compose_developer_instructions(system_prompt: Option<&str>, suffix: &str) -> Option<String> {
    system_prompt
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|system_prompt| format!("{system_prompt}{suffix}"))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedKnowledgePlacement {
    SystemPrompt,
    InitialTurnContext,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderDescriptor {
    pub id: &'static str,
    pub aliases: &'static [&'static str],
    pub display_name: &'static str,
    pub short_name: &'static str,
    pub model_hint: &'static str,
    pub model_aliases: &'static [(&'static str, &'static str)],
    pub help_limits: Option<&'static str>,
    pub card_color: u32,
    pub credential_env_keys: &'static [&'static str],
    pub channel_suffix: Option<&'static str>,
    pub default_channel_provider: bool,
    pub capabilities: ProviderCapabilities,
    pub execution_adapter: ProviderExecutionAdapter,
    pub session_features: SessionFeatures,
    pub readiness_adapter: ProviderReadinessAdapter,
    pub default_behavior: ProviderDefaultBehavior,
    pub default_context_window: u64,
    pub context_window_known: bool,
    pub supports_restricted_tool_policy: bool,
    pub supports_tui_hosting: bool,
    pub system_prompt_transport: &'static str,
    pub skill_layout: Option<SkillLayout>,
    pub skill_invocation: Option<SkillInvocation>,
    pub supports_deferred_tool_search: bool,
    pub developer_instructions_suffix: Option<&'static str>,
    pub launch_context_fallback: Option<LaunchContextFallback>,
    pub shared_knowledge_placement: SharedKnowledgePlacement,
    pub model_tiers: ModelTiers,
    pub curated_models: &'static [CuratedModelAlias],
    pub model_catalog_source: Option<ModelCatalogSource>,
    pub model_catalog_excludes_unknown: bool,
    pub effort_spec: EffortSpec,
    pub choice_prompt: ChoicePromptSpec,
    pub archives_replaced_session_threads: bool,
    pub quota_scope: QuotaScope,
    pub login_check_argv: Option<&'static [&'static str]>,
    pub doctor_check_id: &'static str,
}

pub const fn provider_catalog() -> &'static [ProviderDescriptor] {
    PROVIDER_CATALOG
}

pub fn descriptor_by_canonical_id(id: &str) -> Option<&'static ProviderDescriptor> {
    provider_catalog().iter().find(|entry| entry.id == id)
}

pub fn provider_for_channel_suffix(suffix: &str) -> Option<ProviderKind> {
    let normalized = suffix.trim_start_matches('-');
    provider_catalog()
        .iter()
        .find(|entry| {
            entry
                .channel_suffix
                .is_some_and(|value| value.trim_start_matches('-') == normalized)
        })
        .and_then(ProviderDescriptor::kind)
}

pub fn default_channel_provider() -> ProviderKind {
    provider_catalog()
        .iter()
        .find(|entry| entry.default_channel_provider)
        .and_then(ProviderDescriptor::kind)
        .expect("provider catalog must define a default channel provider")
}

pub fn curated_model_aliases_for_source(
    source: ModelCatalogSource,
) -> &'static [CuratedModelAlias] {
    provider_catalog()
        .iter()
        .find(|entry| entry.model_catalog_source == Some(source))
        .map_or(&[], |entry| entry.curated_models)
}

pub fn provider_auth_check_argv(binary: &str) -> Option<&'static [&'static str]> {
    provider_catalog()
        .iter()
        .find(|entry| entry.capabilities.binary_name == binary)
        .and_then(|entry| entry.login_check_argv)
}

impl ProviderKind {
    pub fn doctor_check_id(&self) -> &'static str {
        if !self.is_supported() {
            return "provider_unsupported";
        }
        descriptor_by_canonical_id(self.as_str())
            .map_or("provider_unsupported", |entry| entry.doctor_check_id)
    }
}

const RETIRED_PROVIDER_IDS: &[&str] = &["gemini", "grok", "opencode", "qwen"];

pub fn retired_provider_ids() -> &'static [&'static str] {
    RETIRED_PROVIDER_IDS
}

pub fn retired_provider_id(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    RETIRED_PROVIDER_IDS
        .iter()
        .copied()
        .find(|id| *id == normalized)
}

const FROZEN_FIRST_COUNTERPART: &[(&str, &str)] = &[
    ("claude", "codex"),
    ("codex", "claude"),
    ("antigravity", "codex"),
];

pub fn derived_counterpart_ids(provider_id: &str) -> Vec<&'static str> {
    let first = FROZEN_FIRST_COUNTERPART
        .iter()
        .find(|(id, _)| *id == provider_id)
        .map(|(_, first)| *first);
    let mut rest: Vec<&'static str> = provider_catalog()
        .iter()
        .map(|entry| entry.id)
        .filter(|id| *id != provider_id && Some(*id) != first)
        .collect();
    rest.sort_unstable();
    match first {
        Some(first) => std::iter::once(first).chain(rest).collect(),
        None => rest,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderInput {
    Resume,
    Attachment,
}

impl ProviderDescriptor {
    pub fn require(&self, input: ProviderInput) -> Feature<()> {
        match input {
            ProviderInput::Resume => {
                self.session_features.resume?;
                self.capabilities
                    .supports_resume
                    .then_some(())
                    .ok_or("이 AI는 이전 대화의 재개를 지원하지 않아요.")
            }
            ProviderInput::Attachment => self
                .capabilities
                .supports_attachments
                .then_some(())
                .ok_or("이 AI는 첨부 파일을 받을 수 없어요. 파일 없이 글만 보내 주세요."),
        }
    }

    pub fn matches_id_or_alias(&self, normalized: &str) -> bool {
        self.id == normalized || self.aliases.contains(&normalized)
    }

    pub fn kind(&self) -> Option<ProviderKind> {
        Some(match self.id {
            "claude" => ProviderKind::Claude,
            "codex" => ProviderKind::Codex,
            "antigravity" => ProviderKind::Antigravity,
            _ => return None,
        })
    }
}

use SessionFile::{Conversations, Projects, Rollouts};
use SettingMethod::{AcpOption, Hosted};
use TuiSetting::{LiveTui, RelaunchTui};

const VISIBLE_THINKING: Feature<&str> = Ok("완성된 공개 생각 줄");
const CLAUDE_CURATED_MODELS: &[CuratedModelAlias] = &[
    CuratedModelAlias {
        selector: "fable",
        label: "Fable",
    },
    CuratedModelAlias {
        selector: "opus",
        label: "Opus",
    },
    CuratedModelAlias {
        selector: "sonnet",
        label: "Sonnet",
    },
    CuratedModelAlias {
        selector: "haiku",
        label: "Haiku",
    },
    CuratedModelAlias {
        selector: "fable[1m]",
        label: "Fable (extended context)",
    },
    CuratedModelAlias {
        selector: "sonnet[1m]",
        label: "Sonnet (extended context)",
    },
    CuratedModelAlias {
        selector: "opus[1m]",
        label: "Opus (extended context)",
    },
    CuratedModelAlias {
        selector: "opusplan",
        label: "Opus Plan",
    },
];
const CLAUDE_STATIC_EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const AGY_AUTH_CHECK: &[&str] = &["agy", "login", "--status"];

const PROVIDER_CATALOG: &[ProviderDescriptor] = &[
    ProviderDescriptor {
        id: "claude",
        aliases: &[],
        display_name: "Claude",
        short_name: "Claude",
        model_hint: "기본값, 추천 Claude 모델, 직접 입력한 모델 이름",
        model_aliases: &[],
        help_limits: None,
        card_color: 0xD97706,
        credential_env_keys: &["ANTHROPIC_API_KEY"],
        channel_suffix: Some("-cc"),
        default_channel_provider: true,
        capabilities: ProviderExecutionAdapter::Claude.supported_capabilities(),
        execution_adapter: ProviderExecutionAdapter::Claude,
        session_features: SessionFeatures {
            transcript: Ok(Projects),
            effort: Ok(Hosted(LiveTui)),
            compact: Ok(ProviderCompactionAdapter::ClaudeEnvironment),
            resume: Ok(Projects),
            fast: Ok(LiveTui),
            usage: Ok(Projects),
            thinking: VISIBLE_THINKING,
        },
        readiness_adapter: ProviderReadinessAdapter::Claude,
        default_behavior: ProviderDefaultBehavior {
            resume_without_reset: true,
            runtime_model: None,
        },
        default_context_window: 1_000_000,
        context_window_known: true,
        supports_restricted_tool_policy: true,
        supports_tui_hosting: true,
        system_prompt_transport: "native",
        skill_layout: Some(SkillLayout::CommandFiles),
        skill_invocation: Some(SkillInvocation::SkillTool),
        supports_deferred_tool_search: true,
        developer_instructions_suffix: None,
        launch_context_fallback: Some(LaunchContextFallback::AllowLaunchPrevious),
        shared_knowledge_placement: SharedKnowledgePlacement::SystemPrompt,
        model_tiers: ModelTiers {
            id_prefix: "claude",
            highest_requires_work: false,
            middle: &["sonnet"],
            highest: &["opus"],
        },
        curated_models: CLAUDE_CURATED_MODELS,
        model_catalog_source: Some(ModelCatalogSource::CuratedAndGatewayCache),
        model_catalog_excludes_unknown: false,
        effort_spec: EffortSpec {
            static_levels: CLAUDE_STATIC_EFFORT_LEVELS,
            supports_ultra_probe: true,
            verify_on_model_change: false,
        },
        choice_prompt: ChoicePromptSpec {
            supports_question_forms: true,
            supports_hosted_session_choices: true,
            folder_trust_covers_repository: true,
            folder_trust_confirm_down: true,
            supports_hook_choice_requests: true,
            first_launch_consent_notice: true,
        },
        archives_replaced_session_threads: true,
        quota_scope: QuotaScope::PerAuthProfile,
        login_check_argv: Some(CLAUDE_AUTH_CHECK),
        doctor_check_id: "provider_claude",
    },
    ProviderDescriptor {
        id: "codex",
        aliases: &[],
        display_name: "Codex",
        short_name: "Codex",
        model_hint: "기본값, 이 컴퓨터의 Codex 목록, 직접 입력한 모델 이름",
        model_aliases: &[
            ("gpt-5-codex", "gpt-5-codex"),
            ("o3", "o3"),
            ("o4-mini", "o4-mini"),
        ],
        help_limits: Some("Codex 채널에 없는 것: 자리를 비운 사이 요약, 예약 글 안내"),
        card_color: 0x10B981,
        credential_env_keys: &["OPENAI_API_KEY"],
        channel_suffix: Some("-cdx"),
        default_channel_provider: false,
        capabilities: ProviderExecutionAdapter::Codex.supported_capabilities(),
        execution_adapter: ProviderExecutionAdapter::Codex,
        session_features: SessionFeatures {
            transcript: Ok(Rollouts),
            effort: Ok(Hosted(RelaunchTui)),
            compact: Ok(ProviderCompactionAdapter::CodexCli),
            resume: Ok(Rollouts),
            fast: Ok(RelaunchTui),
            usage: Ok(Rollouts),
            thinking: VISIBLE_THINKING,
        },
        readiness_adapter: ProviderReadinessAdapter::Codex,
        default_behavior: ProviderDefaultBehavior {
            resume_without_reset: true,
            runtime_model: None,
        },
        default_context_window: CODEX_FALLBACK_CONTEXT_WINDOW,
        context_window_known: true,
        supports_restricted_tool_policy: true,
        supports_tui_hosting: true,
        system_prompt_transport: "native",
        skill_layout: Some(SkillLayout::SkillDirs),
        skill_invocation: Some(SkillInvocation::LocalSkillMd),
        supports_deferred_tool_search: false,
        developer_instructions_suffix: Some(CODEX_DEVELOPER_INSTRUCTIONS_SUFFIX),
        launch_context_fallback: Some(LaunchContextFallback::RestartPairs),
        shared_knowledge_placement: SharedKnowledgePlacement::InitialTurnContext,
        model_tiers: ModelTiers {
            id_prefix: "gpt",
            highest_requires_work: false,
            middle: &["astra"],
            highest: &["astra"],
        },
        curated_models: &[],
        model_catalog_source: Some(ModelCatalogSource::LocalModelsCache),
        model_catalog_excludes_unknown: true,
        effort_spec: EffortSpec {
            static_levels: &[],
            supports_ultra_probe: false,
            verify_on_model_change: true,
        },
        choice_prompt: ChoicePromptSpec {
            supports_question_forms: true,
            ..ChoicePromptSpec::NONE
        },
        archives_replaced_session_threads: false,
        quota_scope: QuotaScope::PerAuthProfile,
        login_check_argv: Some(CODEX_AUTH_CHECK),
        doctor_check_id: "provider_codex",
    },
    ProviderDescriptor {
        id: "antigravity",
        aliases: &["agy"],
        display_name: "Antigravity",
        short_name: "agy",
        model_hint: "기본값, 최근 agy 모델 목록, 직접 입력한 모델 이름",
        model_aliases: &[],
        help_limits: Some(
            "Antigravity 채널 미지원: 빠른 모드, 하위 에이전트 카드, 백그라운드 작업 완료 카드(종료까지 턴 유지), 부재중 요약, 예약 글 안내, 터미널 직접 입력, 읽기 도구 전용 채널",
        ),
        card_color: 0x7C3AED,
        credential_env_keys: &["NVIDIA_API_KEY"],
        channel_suffix: Some("-ag"),
        default_channel_provider: false,
        capabilities: ProviderExecutionAdapter::StreamJsonCli(StreamJsonDialectId::Agy)
            .supported_capabilities(),
        execution_adapter: ProviderExecutionAdapter::StreamJsonCli(StreamJsonDialectId::Agy),
        session_features: SessionFeatures {
            transcript: Ok(Conversations),
            effort: Ok(AcpOption),
            compact: Ok(ProviderCompactionAdapter::AgyRecorded),
            resume: Ok(Conversations),
            fast: Err("이 AI에는 빠른 모드가 없어요."),
            usage: Ok(Conversations),
            thinking: VISIBLE_THINKING,
        },
        readiness_adapter: ProviderReadinessAdapter::GenericBanner(StreamJsonDialectId::Agy),
        default_behavior: ProviderDefaultBehavior {
            resume_without_reset: true,
            runtime_model: None,
        },
        default_context_window: 0,
        context_window_known: false,
        supports_restricted_tool_policy: false,
        supports_tui_hosting: false,
        system_prompt_transport: "envelope",
        skill_layout: Some(SkillLayout::SkillDirs),
        skill_invocation: Some(SkillInvocation::SlashInput),
        supports_deferred_tool_search: false,
        developer_instructions_suffix: None,
        launch_context_fallback: Some(LaunchContextFallback::RestartPairs),
        shared_knowledge_placement: SharedKnowledgePlacement::InitialTurnContext,
        model_tiers: ModelTiers {
            id_prefix: "gemini",
            highest_requires_work: true,
            middle: &["neon"],
            highest: &["carbon"],
        },
        curated_models: &[],
        model_catalog_source: Some(ModelCatalogSource::AcpRecordedOptions),
        model_catalog_excludes_unknown: false,
        effort_spec: EffortSpec {
            static_levels: &[],
            supports_ultra_probe: false,
            verify_on_model_change: false,
        },
        choice_prompt: ChoicePromptSpec::NONE,
        archives_replaced_session_threads: false,
        quota_scope: QuotaScope::PerModel,
        login_check_argv: Some(AGY_AUTH_CHECK),
        doctor_check_id: "provider_antigravity",
    },
];

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProviderCatalogEntry {
    pub id: String,
    pub display_name: String,
    pub channel_suffix: Option<String>,
    pub binary_name: String,
    pub execution_surface: String,
    pub supports_resume: bool,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_unavailable_reason: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_attachments: Option<bool>,
    #[cfg_attr(feature = "dashboard-ts", ts(optional))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments_unavailable_reason: Option<String>,
    pub supports_structured_output: bool,
    pub supports_tool_stream: bool,
    pub supports_restricted_tool_policy: bool,
    pub supports_tui_hosting: bool,
    pub system_prompt_transport: String,
    pub context_window_tokens: Option<u64>,
}

impl ProviderCatalogEntry {
    pub fn from_descriptor(entry: &ProviderDescriptor) -> Self {
        let resume = entry.require(ProviderInput::Resume);
        let attachments = entry.require(ProviderInput::Attachment);
        Self {
            id: entry.id.to_string(),
            display_name: entry.display_name.to_string(),
            channel_suffix: entry.channel_suffix.map(str::to_string),
            binary_name: entry.capabilities.binary_name.to_string(),
            execution_surface: entry.execution_adapter.execution_surface().to_string(),
            supports_resume: resume.is_ok(),
            resume_unavailable_reason: resume.err().map(str::to_owned),
            supports_attachments: Some(attachments.is_ok()),
            attachments_unavailable_reason: attachments.err().map(str::to_owned),
            supports_structured_output: entry.capabilities.supports_structured_output,
            supports_tool_stream: entry.capabilities.supports_tool_stream,
            supports_restricted_tool_policy: entry.supports_restricted_tool_policy,
            supports_tui_hosting: entry.supports_tui_hosting,
            system_prompt_transport: entry.system_prompt_transport.to_string(),
            context_window_tokens: entry
                .context_window_known
                .then_some(entry.default_context_window),
        }
    }
}

pub fn public_provider_catalog() -> Vec<ProviderCatalogEntry> {
    provider_catalog()
        .iter()
        .map(ProviderCatalogEntry::from_descriptor)
        .collect()
}

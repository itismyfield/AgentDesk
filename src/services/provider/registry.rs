use crate::services::claude_command::ClaudeBinary;
use crate::services::platform::{BinaryResolution, resolve_agy_binary, resolve_provider_binary};
use crate::services::provider_auth::ProviderAuthSpec;

use crate::domain::provider::{
    CLAUDE_AUTH_CHECK, CODEX_AUTH_CHECK, ProviderDescriptor, ProviderKind, provider_catalog,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderRegistryEntry {
    descriptor: &'static ProviderDescriptor,
    pub auth: ProviderAuthSpec,
}

impl std::ops::Deref for ProviderRegistryEntry {
    type Target = ProviderDescriptor;
    fn deref(&self) -> &ProviderDescriptor {
        self.descriptor
    }
}

const CLAUDE_AUTH_PATHS: &[&str] = &["~/.claude/.credentials.json"];
const CODEX_AUTH_PATHS: &[&str] = &["~/.codex/auth.json"];
const PROVIDER_REGISTRY: &[ProviderRegistryEntry] = &[
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[0],
        auth: ProviderAuthSpec {
            credential_paths: CLAUDE_AUTH_PATHS,
            env_keys: provider_catalog()[0].credential_env_keys,
            auth_check_argv: Some(CLAUDE_AUTH_CHECK),
        },
    },
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[1],
        auth: ProviderAuthSpec {
            credential_paths: CODEX_AUTH_PATHS,
            env_keys: provider_catalog()[1].credential_env_keys,
            auth_check_argv: Some(CODEX_AUTH_CHECK),
        },
    },
    ProviderRegistryEntry {
        descriptor: &provider_catalog()[2],
        auth: ProviderAuthSpec {
            credential_paths: &[],
            env_keys: &[],
            auth_check_argv: None,
        },
    },
];

pub fn provider_registry() -> &'static [ProviderRegistryEntry] {
    PROVIDER_REGISTRY
}

pub fn supported_provider_ids() -> Vec<&'static str> {
    provider_registry().iter().map(|entry| entry.id).collect()
}

pub fn intern_provider_id(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    provider_registry()
        .iter()
        .find(|entry| entry.matches_id_or_alias(&normalized))
        .map(|entry| entry.id)
}

pub fn resolve_login_binary(provider: &ProviderKind) -> Option<BinaryResolution> {
    match provider {
        ProviderKind::Claude => ClaudeBinary::resolve().ok().map(|(_, binary)| binary),
        ProviderKind::Codex => Some(resolve_provider_binary("codex")),
        ProviderKind::Antigravity => Some(resolve_agy_binary()),
        ProviderKind::Unsupported(_) => None,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    use super::*;
    use crate::domain::provider::{
        ProviderDefaultBehavior, ProviderExecutionAdapter, ProviderReadinessAdapter,
        SessionFeatures,
    };

    const UNAVAILABLE: &str = "이 AI는 단일 요청만 처리합니다.";
    pub const fn descriptor(resume: bool, attachments: bool) -> ProviderDescriptor {
        let adapter = ProviderExecutionAdapter::SimpleCli {
            resume,
            attachments,
        };
        ProviderDescriptor {
            id: adapter.provider_id(),
            aliases: &[],
            display_name: "Limited CLI",
            short_name: "Limited CLI",
            model_hint: "모델 이름 또는 default",
            model_aliases: &[],
            help_limits: None,
            card_color: 0x5865F2,
            credential_env_keys: &[],
            channel_suffix: None,
            default_channel_provider: false,
            capabilities: adapter.supported_capabilities(),
            execution_adapter: adapter,
            session_features: SessionFeatures {
                transcript: Err(UNAVAILABLE),
                effort: Err(UNAVAILABLE),
                compact: Err(UNAVAILABLE),
                resume: if resume {
                    Ok(crate::domain::provider::SessionFile::Projects)
                } else {
                    Err("이 AI는 대화를 저장하지 않아 이전 대화를 재개할 수 없어요.")
                },
                fast: Err(UNAVAILABLE),
                usage: Err(UNAVAILABLE),
                thinking: Err(UNAVAILABLE),
            },
            readiness_adapter: ProviderReadinessAdapter::SimpleCli,
            default_behavior: ProviderDefaultBehavior {
                resume_without_reset: false,
                runtime_model: None,
            },
            default_context_window: 0,
            context_window_known: false,
            supports_restricted_tool_policy: false,
            supports_tui_hosting: false,
            system_prompt_transport: "none",
            skill_layout: None,
            skill_invocation: None,
            supports_deferred_tool_search: false,
            developer_instructions_suffix: None,
            launch_context_fallback: None,
            shared_knowledge_placement:
                crate::domain::provider::SharedKnowledgePlacement::InitialTurnContext,
            model_tiers: crate::domain::provider::ModelTiers {
                id_prefix: "",
                highest_requires_work: false,
                middle: &[],
                highest: &[],
            },
            curated_models: &[],
            model_catalog_source: None,
            model_catalog_excludes_unknown: false,
            effort_spec: crate::domain::provider::EffortSpec {
                static_levels: &[],
                supports_ultra_probe: false,
                verify_on_model_change: false,
            },
            choice_prompt: crate::domain::provider::ChoicePromptSpec::NONE,
            archives_replaced_session_threads: false,
            quota_scope: crate::domain::provider::QuotaScope::PerAuthProfile,
            login_check_argv: None,
            doctor_check_id: "provider_limited_cli",
        }
    }
    pub const fn registration(descriptor: &'static ProviderDescriptor) -> ProviderRegistryEntry {
        ProviderRegistryEntry {
            descriptor,
            auth: ProviderAuthSpec {
                credential_paths: &[],
                env_keys: &[],
                auth_check_argv: None,
            },
        }
    }
    pub const LIMITED_DESCRIPTOR: ProviderDescriptor = descriptor(false, false);
    pub const LIMITED: ProviderRegistryEntry = registration(&LIMITED_DESCRIPTOR);
}

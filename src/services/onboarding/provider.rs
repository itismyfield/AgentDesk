//! Provider check + AI prompt generation handlers for the onboarding flow.
//!
//! Extracted from the historical monolithic `onboarding.rs`. These handlers
//! are intentionally self-contained — they only use upstream service helpers
//! (`crate::services::platform`, `crate::services::provider_exec`) and do not
//! depend on any private helpers from the parent `onboarding` module.

use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};

use crate::services::provider::ProviderKind;
use crate::services::provider_exec;

const DEFAULT_PROMPT_GENERATION_TIMEOUT_SECS: u64 = 30;

// ── Provider Check ──────────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct CheckProviderBody {
    pub provider: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
#[serde(untagged)]
pub enum OnboardingProviderCheckResponse {
    Checked {
        installed: bool,
        logged_in: bool,
        version: Option<String>,
        path: Option<String>,
        canonical_path: Option<String>,
        source: Option<String>,
        failure_kind: Option<String>,
        attempts: Vec<String>,
    },
    Error {
        error: &'static str,
    },
}

/// POST /api/onboarding/check-provider
/// Checks if a CLI provider (claude/codex) is installed and authenticated.
pub async fn check_provider(
    body: CheckProviderBody,
) -> (StatusCode, Json<OnboardingProviderCheckResponse>) {
    let cmd = match body.provider.as_str() {
        "claude" => "claude",
        "codex" => "codex",
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(OnboardingProviderCheckResponse::Error {
                    error: "provider must be 'claude' or 'codex'",
                }),
            );
        }
    };

    // Resolve binary using the exact same provider-specific resolver as the runtime,
    // including known-path fallbacks (~/bin, /opt/homebrew/bin, etc.).
    // This ensures onboarding and actual launch always agree on availability.
    let probe = {
        let provider = cmd.to_string();
        tokio::task::spawn_blocking(move || {
            crate::services::platform::probe_provider_binary_version(&provider)
        })
        .await
        .ok()
    }
    .unwrap_or_else(|| crate::services::platform::probe_provider_binary_version(cmd));
    let resolution = probe.resolution;
    let mut failure_kind = resolution.failure_kind.clone();

    if resolution.resolved_path.is_none() {
        return (
            StatusCode::OK,
            Json(OnboardingProviderCheckResponse::Checked {
                installed: false,
                logged_in: false,
                version: None,
                path: None,
                canonical_path: None,
                source: None,
                failure_kind: resolution.failure_kind,
                attempts: resolution.attempts,
            }),
        );
    }

    let version = probe.version_output;
    let probe_failure_kind = probe.probe_failure_kind;
    if failure_kind.is_none() {
        failure_kind = probe_failure_kind.clone();
    }

    // Check login (heuristic: config directory exists with content)
    let logged_in = dirs::home_dir()
        .map(|home| {
            let config_dir = if cmd == "claude" {
                home.join(".claude")
            } else {
                home.join(".codex")
            };
            config_dir.is_dir()
        })
        .unwrap_or(false);

    (
        StatusCode::OK,
        Json(OnboardingProviderCheckResponse::Checked {
            installed: true,
            logged_in,
            version,
            path: resolution.resolved_path,
            canonical_path: resolution.canonical_path,
            source: resolution.source,
            failure_kind,
            attempts: resolution.attempts,
        }),
    )
}

// ── AI Prompt Generation ────────────────────────────────────

#[derive(Debug, Deserialize)]
pub struct GeneratePromptBody {
    pub name: String,
    pub description: String,
    pub provider: Option<String>,
}

fn prompt_generation_provider(requested: Option<&str>) -> ProviderKind {
    requested
        .filter(|provider| !provider.trim().is_empty())
        .map(ProviderKind::from_str_or_unsupported)
        .unwrap_or(ProviderKind::Claude)
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingPromptResponse {
    prompt: String,
    source: &'static str,
}

/// POST /api/onboarding/generate-prompt
/// Generates a system prompt for a custom agent using the local CLI.
pub async fn generate_prompt(
    body: GeneratePromptBody,
) -> (StatusCode, Json<OnboardingPromptResponse>) {
    let provider = prompt_generation_provider(body.provider.as_deref());

    let instruction = format!(
        "다음 AI 에이전트의 시스템 프롬프트를 한국어로 작성해줘.\n\
         이름: {}\n설명: {}\n\n\
         에이전트의 역할, 핵심 능력, 소통 스타일을 포함해서 5-10줄로 작성해.\n\
         시스템 프롬프트 텍스트만 출력하고 다른 설명은 붙이지 마.",
        body.name, body.description
    );

    let timeout_secs = DEFAULT_PROMPT_GENERATION_TIMEOUT_SECS;
    let result = provider_exec::execute_simple_with_timeout(
        provider,
        instruction,
        std::time::Duration::from_secs(timeout_secs),
        "onboarding prompt generation".to_string(),
    )
    .await;

    if let Ok(text) = result {
        if !text.trim().is_empty() {
            return (
                StatusCode::OK,
                Json(OnboardingPromptResponse {
                    prompt: text.trim().to_owned(),
                    source: "ai",
                }),
            );
        }
    }

    // Fallback to template
    let fallback = format!(
        "당신은 '{name}'입니다. {desc}\n\n\
         ## 역할\n\
         - 위 설명에 맞는 업무를 수행합니다\n\
         - 사용자의 요청에 정확하고 친절하게 응답합니다\n\n\
         ## 소통 원칙\n\
         - 한국어로 소통합니다\n\
         - 간결하고 명확하게 답변합니다\n\
         - 필요시 확인 질문을 합니다",
        name = body.name,
        desc = body.description,
    );

    (
        StatusCode::OK,
        Json(OnboardingPromptResponse {
            prompt: fallback,
            source: "template",
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_generation_rejects_explicit_retired_providers_at_execution_boundary() {
        for requested in ["qwen", "grok"] {
            let provider = prompt_generation_provider(Some(requested));
            assert_eq!(provider, ProviderKind::Unsupported(requested.to_string()));
            assert!(provider.execution_adapter().is_none());
        }
        for requested in ["agy", "antigravity"] {
            assert_eq!(
                prompt_generation_provider(Some(requested)),
                ProviderKind::Antigravity
            );
        }
        assert_eq!(prompt_generation_provider(None), ProviderKind::Claude);
    }
}

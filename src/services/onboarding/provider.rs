use std::time::Duration;

use axum::{Json, http::StatusCode};
use serde::{Deserialize, Serialize};

use super::dependencies::{ProgramState, program};
use crate::domain::provider::ProviderKind;
use crate::services::platform::BinaryResolution;
use crate::services::provider::registry::supported_provider_ids;
use crate::services::provider_exec;
use crate::services::session_host::registry::EngineInstall;

const DEFAULT_PROMPT_GENERATION_TIMEOUT_SECS: u64 = 30;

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
        install: EngineInstall,
        login: &'static str,
        version: Option<String>,
        path: Option<String>,
        canonical_path: Option<String>,
        source: Option<String>,
        failure_kind: Option<String>,
        attempts: Vec<String>,
    },
    Error {
        error: String,
    },
}

async fn claude_setup_complete() -> Option<bool> {
    let path = adk_runtime::services::mcp_config::claude_config_path()?;
    let bytes = tokio::fs::read(path).await.ok()?;
    let config: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    config["hasCompletedOnboarding"].as_bool()
}

pub async fn check_provider(
    body: CheckProviderBody,
) -> (StatusCode, Json<OnboardingProviderCheckResponse>) {
    let Some((provider, cmd, setup)) =
        ProviderKind::from_str(&body.provider).and_then(|provider| {
            let cmd = provider.capabilities()?.binary_name;
            Some((provider, cmd, program(cmd)?))
        })
    else {
        let error = format!(
            "provider must be one of {}",
            supported_provider_ids().join(", ")
        );
        return (
            StatusCode::BAD_REQUEST,
            Json(OnboardingProviderCheckResponse::Error { error }),
        );
    };
    let probe = tokio::task::spawn_blocking(move || {
        crate::services::platform::probe_provider_binary_version(cmd)
    })
    .await
    .unwrap_or_else(|_| crate::services::platform::probe_provider_binary_version(cmd));
    let resolution = probe.resolution;
    let mut failure_kind = resolution.failure_kind.clone().or(probe.probe_failure_kind);
    let installed = resolution.resolved_path.is_some();
    let version = probe.version_output;

    let first_run = version.is_some()
        && provider == ProviderKind::Claude
        && claude_setup_complete().await != Some(true);
    let status = if first_run || (installed && version.is_none()) {
        ProgramState::Unavailable
    } else {
        provider_login_status(&provider, &resolution).await
    };
    if status == ProgramState::Unavailable {
        failure_kind.get_or_insert_with(|| "login_unavailable".into());
    }
    let logged_in = status == ProgramState::Ready;

    (
        StatusCode::OK,
        Json(OnboardingProviderCheckResponse::Checked {
            installed,
            logged_in,
            install: setup.install,
            login: if first_run {
                "Claude 첫 설정이 끝났는지 확인하지 못했어요. 터미널에서 claude 명령을 한 번 실행해 첫 설정을 마친 뒤 다시 확인해 주세요."
            } else if status == ProgramState::Unavailable {
                "CLI 상태를 확인할 수 없어요. 실행 경로와 권한을 확인한 뒤 다시 검사해 주세요."
            } else {
                setup.manual
            },
            version,
            path: resolution.resolved_path,
            canonical_path: resolution.canonical_path,
            source: resolution.source,
            failure_kind,
            attempts: resolution.attempts,
        }),
    )
}

pub async fn provider_login_status(
    provider: &ProviderKind,
    resolution: &BinaryResolution,
) -> ProgramState {
    use ProgramState::*;
    if resolution.resolved_path.is_none() {
        return Missing;
    }
    if ProviderKind::from_str(&resolution.requested_binary).as_ref() != Some(provider) {
        return Unavailable;
    }
    match crate::services::platform::binary_resolver::probe_provider_login(resolution).await {
        Some(true) => Ready,
        Some(false) => LoginRequired,
        None => Unavailable,
    }
}

pub(super) async fn diagnose(check: &str) -> Result<(), String> {
    let providers = if check == "providers" {
        supported_provider_ids()
    } else {
        vec![check]
    };
    let mut actions = Vec::new();
    for provider in providers {
        match require_provider(provider).await {
            Ok(()) => return Ok(()),
            Err(action) => actions.push(action),
        }
    }
    Err(format!(
        "AI 서비스 준비 단계에서 하나 이상 로그인한 뒤 다시 확인하세요. {}",
        actions.join(" / ")
    ))
}

pub async fn require_provider(provider: &str) -> Result<(), String> {
    let (_, Json(reply)) = check_provider(CheckProviderBody {
        provider: provider.into(),
    })
    .await;
    use OnboardingProviderCheckResponse::*;
    match reply {
        Checked {
            logged_in: true, ..
        } => Ok(()),
        Checked {
            failure_kind: Some(reason),
            login,
            ..
        } if reason != "not_found" => Err(format!(
            "{provider}: CLI 확인 불가. 실행 경로와 권한을 확인하세요. {login}"
        )),
        Checked {
            installed: true,
            login,
            ..
        } => Err(format!("{provider}: 로그인 필요. {login}")),
        Checked { install, login, .. } => Err(format!(
            "{provider}: CLI 설치가 필요합니다. {} / {login}",
            super::dependencies::install_hint(install)
        )),
        Error { error } => Err(error),
    }
}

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
        Duration::from_secs(timeout_secs),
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

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn agy_check_reports_the_cli_login_status() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let dir = tempfile::tempdir().unwrap();
        let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "CLAUDE_CONFIG_DIR",
            dir.path(),
        );
        for (provider, variable, args) in [
            ("claude", "AGENTDESK_CLAUDE_PATH", "auth status"),
            ("codex", "AGENTDESK_CODEX_PATH", "login status"),
            ("antigravity", "AGENTDESK_AGY_PATH", "login --status"),
        ] {
            for (login_exit, expected) in [(0, true), (1, false)] {
                let cli = dir.path().join(format!("{provider}-{login_exit}"));
                let script = format!(
                    "#!/bin/sh\n[ \"$1 $2\" = '{args}' ] && exit {login_exit}\n[ \"$1\" = '--version' ] && echo 1.6.4 && exit 0\nexit 2\n"
                );
                std::fs::write(&cli, script).unwrap();
                std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
                let _cli = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                    variable, &cli,
                );
                if provider == "claude" && expected {
                    let config = dir.path().join(".claude.json");
                    let action = require_provider(provider).await.unwrap_err();
                    assert!(action.contains("터미널에서 claude") && action.contains("첫 설정"));
                    assert!(!config.exists());
                    std::fs::write(&config, r#"{"hasCompletedOnboarding":false}"#).unwrap();
                    assert_eq!(require_provider(provider).await.unwrap_err(), action);
                    std::fs::write(config, r#"{"hasCompletedOnboarding":true}"#).unwrap();
                }
                let (status, Json(response)) = check_provider(CheckProviderBody {
                    provider: provider.into(),
                })
                .await;
                assert_eq!(status, StatusCode::OK);
                let response = serde_json::to_value(response).unwrap();
                assert_eq!(response["installed"], true);
                assert_eq!(response["version"], "1.6.4");
                assert_eq!(response["logged_in"], expected);
                assert_eq!(require_provider(provider).await.is_ok(), expected);
            }
        }
    }
}

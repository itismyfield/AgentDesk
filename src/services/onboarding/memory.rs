use serde::{Deserialize, Serialize};

use crate::config::{
    Config, McpMemoryConfig, McpServerAuthConfig, McpServerAuthType, McpServerConfig,
};
use crate::services::memory::MementoBackend;

use super::init::{load_onboarding_config, onboarding_config_path};

pub const ACCESS_KEY_NAME: &str = "ANCHORMIND_ACCESS_KEY";
const SERVER_NAMES: [&str; 2] = ["anchormind", "memento"];
pub const AGENT_INSTALL_PROMPT: &str = "anchormind 저장소(`https://github.com/JinHo-von-Choi/anchormind`)를 내 환경에 클론하고, `docs/INSTALL.md`와 `SKILL.md`를 읽어 다음을 수행해 줘:

1. 시스템 요구사항 확인 (Node.js, PostgreSQL, Redis 가용성)
2. `npm install` 및 `bash setup.sh`로 의존성·.env 생성
3. PostgreSQL과 Redis가 없으면 설치하거나 Docker Compose 권장 구성 제시
4. 마이그레이션(`npm run migrate`) 실행
5. `node bin/memento.js health`로 헬스 체크 통과 확인
6. 현재 사용 중인 AI 클라이언트(Claude Code/Cursor/Codex)의 MCP 설정에 AnchorMind 등록
7. `mcp__anchormind__context` 호출로 동작 검증 (master 키이면 `mcp__anchormind__memory_stats`도 가능)

각 단계 결과를 표로 보고하고, 실패하면 `docs/getting-started/troubleshooting.md`를 참고해 자동 복구를 시도해 줘.";

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryChoice {
    Connect,
    Agent,
    Skip,
}

#[derive(Debug, Deserialize)]
pub struct MemoryBody {
    pub choice: MemoryChoice,
    pub url: Option<String>,
    pub key: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingMemoryResponse {
    pub connected: bool,
    pub error: Option<String>,
    pub first_message: Option<&'static str>,
}

fn configured(config: &Config) -> Option<(String, String)> {
    SERVER_NAMES.iter().find_map(|name| {
        let server = config.mcp_servers.get(*name)?;
        let key = crate::credential::read_secret(server.auth.as_ref()?.token_env_var.as_deref()?)?;
        Some((server.url.clone(), key))
    })
}

pub async fn status() -> OnboardingMemoryResponse {
    let root = crate::config::runtime_root();
    let config = root.and_then(|root| load_onboarding_config(&onboarding_config_path(&root)).ok());
    let checked = match config.as_ref().and_then(configured) {
        Some((url, key)) => MementoBackend::verify_connection(&url, &key).await,
        None => Err(String::new()),
    };
    OnboardingMemoryResponse {
        connected: checked.is_ok(),
        error: None,
        first_message: None,
    }
}

pub async fn choose(body: MemoryBody) -> OnboardingMemoryResponse {
    let chosen = apply(body).await;
    OnboardingMemoryResponse {
        connected: chosen
            .as_ref()
            .is_ok_and(|choice| *choice == MemoryChoice::Connect),
        first_message: (chosen == Ok(MemoryChoice::Agent)).then_some(AGENT_INSTALL_PROMPT),
        error: chosen.err(),
    }
}

async fn apply(body: MemoryBody) -> Result<MemoryChoice, String> {
    let root = crate::config::runtime_root().ok_or("cannot determine runtime root")?;
    let path = onboarding_config_path(&root);
    let mut config = load_onboarding_config(&path)?;
    let mut memory = config.memory.take().unwrap_or_default();
    memory.backend = "file".into();
    if body.choice == MemoryChoice::Connect {
        let (url, key) = (body.url.unwrap_or_default(), body.key.unwrap_or_default());
        MementoBackend::verify_connection(&url, &key).await?;
        super::write_credential_token(&root, ACCESS_KEY_NAME, Some(&key))?;
        let name = SERVER_NAMES
            .into_iter()
            .find(|name| config.mcp_servers.contains_key(*name));
        let auth = McpServerAuthConfig {
            auth_type: McpServerAuthType::Bearer,
            token_env_var: Some(ACCESS_KEY_NAME.into()),
        };
        let server = McpServerConfig {
            url: url.trim().into(),
            auth: Some(auth),
        };
        config
            .mcp_servers
            .insert(name.unwrap_or(SERVER_NAMES[0]).into(), server);
        memory.backend = "memento".into();
        memory.mcp = McpMemoryConfig {
            endpoint: url.trim().into(),
            access_key_env: ACCESS_KEY_NAME.into(),
        };
    }
    config.memory = Some(memory);
    crate::config::save_to_path(&path, &config).map_err(|error| format!("{error:#}"))?;
    Ok(body.choice)
}

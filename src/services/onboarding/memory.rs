use serde::{Deserialize, Serialize};

use crate::config::{
    Config, McpMemoryConfig, McpServerAuthConfig, McpServerAuthType, McpServerConfig,
};
use crate::services::memory::MementoBackend;

use super::init::{load_onboarding_config, onboarding_config_path};

const ACCESS_KEY_NAME: &str = "ANCHORMIND_ACCESS_KEY";
const SERVER_NAMES: [&str; 2] = ["anchormind", "memento"];
const AGENT_INSTALL_PROMPT: &str = include_str!("anchormind_install.md");

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MemoryChoice {
    Connect,
    Agent,
    Skip,
}

#[derive(Deserialize)]
pub struct MemoryBody {
    pub choice: MemoryChoice,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub key: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct OnboardingMemoryResponse {
    pub connected: bool,
    pub error: Option<String>,
    pub first_message: Option<&'static str>,
}

fn configured(config: &Config) -> Option<(&str, String)> {
    SERVER_NAMES.iter().find_map(|name| {
        let server = config.mcp_servers.get(*name)?;
        let key = crate::credential::read_secret(server.auth.as_ref()?.token_env_var.as_deref()?)?;
        Some((server.url.as_str(), key))
    })
}

pub async fn status() -> OnboardingMemoryResponse {
    let root = crate::config::runtime_root();
    let config = root.and_then(|root| load_onboarding_config(&onboarding_config_path(&root)).ok());
    let (connected, error) = match config.as_ref().and_then(configured) {
        Some((url, key)) => {
            let error = MementoBackend::verify_connection(url, &key).await.err();
            (error.is_none(), error)
        }
        None => (false, None),
    };
    OnboardingMemoryResponse {
        connected,
        error,
        first_message: None,
    }
}

pub async fn choose(body: MemoryBody) -> OnboardingMemoryResponse {
    let choice = body.choice;
    let error = apply(body).await.err();
    let done = |wanted| error.is_none() && choice == wanted;
    OnboardingMemoryResponse {
        connected: done(MemoryChoice::Connect),
        first_message: done(MemoryChoice::Agent).then_some(AGENT_INSTALL_PROMPT),
        error,
    }
}

async fn apply(body: MemoryBody) -> Result<(), String> {
    let root = crate::config::runtime_root().ok_or("cannot determine runtime root")?;
    let path = onboarding_config_path(&root);
    let verified = match body.choice {
        MemoryChoice::Connect => {
            let url = MementoBackend::verify_connection(&body.url, &body.key).await?;
            super::write_credential_token(&root, ACCESS_KEY_NAME, Some(&body.key))?;
            Some(url)
        }
        _ => None,
    };
    let mut config = load_onboarding_config(&path)?;
    let mut memory = config.memory.take().unwrap_or_default();
    if let Some(url) = verified {
        let name = SERVER_NAMES
            .into_iter()
            .find(|name| config.mcp_servers.contains_key(*name))
            .unwrap_or(SERVER_NAMES[0]);
        let server = McpServerConfig {
            url: url.clone(),
            auth: Some(McpServerAuthConfig {
                auth_type: McpServerAuthType::Bearer,
                token_env_var: Some(ACCESS_KEY_NAME.into()),
            }),
        };
        config.mcp_servers.insert(name.into(), server);
        memory.backend = "memento".into();
        memory.mcp = McpMemoryConfig {
            endpoint: url,
            access_key_env: ACCESS_KEY_NAME.into(),
        };
    } else if configured(&config).is_none() {
        memory.backend = "file".into();
    }
    config.memory = Some(memory);
    crate::config::save_to_path(&path, &config).map_err(|error| format!("{error:#}"))
}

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
        let key = crate::runtime_layout::secret::read_secret(
            server.auth.as_ref()?.token_env_var.as_deref()?,
        )?;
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

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use axum::{Json, http::HeaderMap, http::StatusCode, response::IntoResponse, routing::post};
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;

    async fn server(key: String) -> String {
        let answer = move |headers: HeaderMap, Json(body): Json<Value>| async move {
            let sent = headers["authorization"].to_str().unwrap().to_owned();
            if sent != format!("Bearer {key}") {
                return (StatusCode::UNAUTHORIZED, format!("rejected {sent}")).into_response();
            }
            let result = match body["method"].as_str() {
                Some("initialize") => json!({"protocolVersion": "2025-06-18"}),
                _ => json!({"tools": [{"name": "context"}]}),
            };
            let reply = json!({"jsonrpc": "2.0", "id": body["id"], "result": result});
            ([("MCP-Session-Id", "fixture")], Json(reply)).into_response()
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = axum::Router::new().route("/mcp", post(answer));
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url
    }

    fn body(choice: MemoryChoice, url: &str, key: &str) -> MemoryBody {
        let (url, key) = (url.into(), key.into());
        MemoryBody { choice, url, key }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn connecting_needs_a_real_answer_and_never_shows_the_key() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let path = onboarding_config_path(root.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let [good, bad] = ["good", "bad"].map(|name| ["fixture", name, "access"].join("-"));
        let url = server(good.clone()).await;
        let token = crate::runtime_layout::credential_token_path(root.path(), ACCESS_KEY_NAME);

        let refused = choose(body(MemoryChoice::Connect, &url, &bad)).await;
        assert!(!refused.connected);
        let refused = refused.error.unwrap();
        assert!(
            refused.contains("401") && !refused.contains(&bad),
            "{refused}"
        );
        assert!(!path.exists() && !token.exists());

        let mut named = Config::default();
        let server = McpServerConfig {
            url: "http://127.0.0.1:1/mcp".into(),
            auth: None,
        };
        named.mcp_servers.insert("memento".into(), server);
        crate::config::save_to_path(&path, &named).unwrap();
        assert!(!status().await.connected);

        let joined = choose(body(MemoryChoice::Connect, &url, &good)).await;
        assert!(joined.connected && joined.error.is_none());
        assert!(status().await.connected);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains(ACCESS_KEY_NAME) && !saved.contains(&good));
        let config = load_onboarding_config(&path).unwrap();
        assert_eq!(config.mcp_servers.len(), 1);
        assert_eq!(config.mcp_servers["memento"].url, url);
        assert_eq!(config.memory.unwrap().backend, "memento");
        let mode = std::fs::metadata(&token).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        for reply in [joined, status().await] {
            assert!(!serde_json::to_string(&reply).unwrap().contains(&good));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn skipping_keeps_files_and_handing_off_gives_the_first_message() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let path = onboarding_config_path(root.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let _key = root.set_value("MEMENTO_ACCESS_KEY", "fixture-only-value");
        for (choice, message) in [(MemoryChoice::Skip, false), (MemoryChoice::Agent, true)] {
            let reply = choose(body(choice, "", "")).await;
            assert!(!reply.connected && reply.error.is_none());
            assert_eq!(reply.first_message.is_some(), message);
            let config = load_onboarding_config(&path).unwrap();
            assert!(config.mcp_servers.is_empty());
            assert_eq!(config.memory.unwrap().backend, "file");
        }
    }
}

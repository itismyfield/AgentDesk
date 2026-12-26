use serde::{Deserialize, Serialize};

use crate::config::{
    Config, MEMORY_SERVERS, McpMemoryConfig, McpServerAuthConfig, McpServerAuthType,
    McpServerConfig,
};
use crate::services::memory::MementoBackend;

use super::init::onboarding_config_path;

const CREDENTIAL_PREFIX: &str = "anchormind-";
const CREDENTIAL_RANDOM_LEN: usize = 16;
const AGENT_INSTALL_PROMPT: &str = include_str!("../../../docs/data/anchormind-install.txt");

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

fn configured(config: &Config) -> Option<(&str, Option<String>)> {
    MEMORY_SERVERS.iter().find_map(|name| {
        let server = config.mcp_servers.get(*name)?;
        let key = match &server.auth {
            Some(auth) => Some(crate::config::read_secret(auth.token_env_var.as_deref()?)?),
            None => None,
        };
        Some((server.url.as_str(), key))
    })
}

pub async fn status() -> OnboardingMemoryResponse {
    let config = super::init::saved_config().unwrap_or_default();
    let (connected, error) = match configured(&config) {
        Some((url, key)) => {
            let error = MementoBackend::verify_connection(url, key.as_deref())
                .await
                .err();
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
    let url = match body.choice {
        MemoryChoice::Connect => {
            Some(MementoBackend::verify_connection(&body.url, Some(&body.key)).await?)
        }
        _ => None,
    };
    let mut config = super::init::saved_config().map_err(|_| "Cannot load memory configuration")?;
    let memory = config.memory.get_or_insert_default();
    let mut staged = None;
    let mut replaced = None;
    if let Some(url) = url {
        use std::io::Write;
        crate::runtime_layout::ensure_credential_layout(&root)?;
        let mut file = tempfile::Builder::new()
            .prefix(CREDENTIAL_PREFIX)
            .rand_bytes(CREDENTIAL_RANDOM_LEN)
            .tempfile_in(crate::runtime_layout::credential_dir(&root))
            .map_err(|_| "Cannot create memory credential")?;
        file.write_all(body.key.trim().as_bytes())
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| "Cannot write memory credential")?;
        let reference = format!(
            "file:{}",
            file.path().file_name().unwrap().to_string_lossy()
        );
        staged = Some(file);
        let name = MEMORY_SERVERS
            .into_iter()
            .find(|name| config.mcp_servers.contains_key(*name))
            .unwrap_or(MEMORY_SERVERS[0]);
        let server = McpServerConfig {
            url: url.clone(),
            auth: Some(McpServerAuthConfig {
                auth_type: McpServerAuthType::Bearer,
                token_env_var: Some(reference.clone()),
            }),
        };
        replaced = (config.mcp_servers.insert(name.into(), server))
            .and_then(|server| server.auth?.token_env_var);
        memory.backend = "memento".into();
        memory.mcp = McpMemoryConfig {
            endpoint: url,
            access_key_env: reference,
        };
    } else {
        memory.backend = "file".into();
    }
    crate::config::save_to_path(&path, &config).map_err(|_| "Cannot save memory configuration")?;
    if let Some(mut file) = staged {
        file.disable_cleanup(true);
    }
    let in_use = |reference: &String| {
        let mut auths = config.mcp_servers.values().filter_map(|s| s.auth.as_ref());
        auths.any(|auth| auth.token_env_var.as_ref() == Some(reference))
    };
    if let Some(reference) = replaced.filter(|reference| !in_use(reference))
        && let Some(file) = reference.strip_prefix("file:")
        && let Some(random) = file.strip_prefix(CREDENTIAL_PREFIX)
        && random.len() == CREDENTIAL_RANDOM_LEN
        && random.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        let _ = std::fs::remove_file(crate::runtime_layout::credential_dir(&root).join(file));
    }
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::super::init::load_onboarding_config;
    use super::*;
    use axum::{Json, http::HeaderMap, http::StatusCode, response::IntoResponse, routing::post};
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;

    async fn server(key: String, tools: &[&str]) -> String {
        let tools = tools
            .iter()
            .map(|name| json!({"name":name}))
            .collect::<Vec<_>>();
        let answer = move |headers: HeaderMap, Json(body): Json<Value>| async move {
            let sent = (headers.get("authorization"))
                .map_or("", |value| value.to_str().unwrap())
                .to_owned();
            if sent == "Bearer fixture-rpc" {
                return Json(
                    json!({"jsonrpc":"2.0","id":body["id"],"error":{"code":-1,"message":sent}}),
                )
                .into_response();
            }
            if sent.trim_start_matches("Bearer ") != key {
                return (StatusCode::UNAUTHORIZED, format!("rejected {sent}")).into_response();
            }
            let result = match body["method"].as_str() {
                Some("initialize") => json!({"protocolVersion": "2025-06-18"}),
                Some("notifications/initialized") => return StatusCode::ACCEPTED.into_response(),
                _ => json!({"tools": tools}),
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
        let [good, bad] = ["good", "bad"].map(|name| ["fixture", name].join("-"));
        let url = server(good.clone(), &["remember", "recall"]).await;
        let credentials = crate::runtime_layout::credential_dir(root.path());

        let refused = choose(body(MemoryChoice::Connect, &url, &bad)).await;
        assert!(!refused.connected);
        let refused = refused.error.unwrap();
        assert!(
            refused.contains("401") && !refused.contains(&bad),
            "{refused}"
        );
        let rpc = choose(body(MemoryChoice::Connect, &url, "fixture-rpc")).await;
        assert!(!rpc.connected && !rpc.error.unwrap().contains("fixture-rpc"));
        assert!(
            !path.exists()
                && (!credentials.exists()
                    || std::fs::read_dir(&credentials).unwrap().next().is_none())
        );

        let open = server(String::new(), &["remember", "recall"]).await;
        for (url, answers) in [(open, true), ("http://127.0.0.1:1/mcp".into(), false)] {
            let mut named = Config::default();
            let server = McpServerConfig { url, auth: None };
            named.mcp_servers.insert("memento".into(), server);
            crate::config::save_to_path(&path, &named).unwrap();
            assert_eq!(status().await.connected, answers);
        }

        let _external = root.set_value("ANCHORMIND_ACCESS_KEY", &bad);
        let joined = choose(body(MemoryChoice::Connect, &url, &good)).await;
        assert!(joined.connected && joined.error.is_none());
        assert!(status().await.connected);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains(&good));
        let config = load_onboarding_config(&path).unwrap();
        assert_eq!(config.mcp_servers.len(), 1);
        assert_eq!(config.mcp_servers["memento"].url, url);
        let memory = config.memory.unwrap();
        assert_eq!(memory.backend, "memento");
        assert!(
            crate::config::read_secret(&memory.mcp.access_key_env).as_deref()
                == Some(good.as_str())
        );
        let token = std::fs::read_dir(&credentials)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let mode = std::fs::metadata(&token).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        for reply in [joined, status().await] {
            assert!(!serde_json::to_string(&reply).unwrap().contains(&good));
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn memory_requires_both_tools_before_saving() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let path = onboarding_config_path(root.path());
        let key = "fixture-original";
        for tools in [vec!["context"], vec!["remember"], vec!["recall"]] {
            let url = server(key.into(), &tools).await;
            let reply = choose(body(MemoryChoice::Connect, &url, key)).await;
            assert!(!reply.connected && reply.error.is_some());
            assert!(!path.exists());
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_reconnect_preserves_the_working_key() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let path = onboarding_config_path(root.path());
        let key = "fixture-original";
        let tools = ["remember", "recall"];
        let url = server(key.into(), &tools).await;
        assert!(
            choose(body(MemoryChoice::Connect, &url, key))
                .await
                .connected
        );
        let config = load_onboarding_config(&path).unwrap();

        let name = &config.memory.as_ref().unwrap().mcp.access_key_env;
        let working = std::fs::read(&path).unwrap();
        std::fs::write(&path, "[broken").unwrap();
        let url = server("replacement".into(), &tools).await;
        let reply = choose(body(MemoryChoice::Connect, &url, "replacement")).await;
        assert!(!reply.connected && reply.error.is_some());
        assert!(crate::config::read_secret(name).as_deref() == Some(key));
        assert!(!config.shared_knowledge_injection_enabled());

        std::fs::write(&path, working).unwrap();
        let reply = choose(body(MemoryChoice::Connect, &url, "replacement")).await;
        assert!(reply.connected && status().await.connected);
        assert!(crate::config::read_secret(name).is_none());

        let handmade = "file:anchormind-prod";
        let file = crate::runtime_layout::credential_dir(root.path()).join("anchormind-prod");
        crate::utils::secret_file::write_secret_file(&file, key).unwrap();
        let mut config = load_onboarding_config(&path).unwrap();
        let server = config.mcp_servers.values_mut().next().unwrap();
        server.auth.as_mut().unwrap().token_env_var = Some(handmade.into());
        crate::config::save_to_path(&path, &config).unwrap();
        let reply = choose(body(MemoryChoice::Connect, &url, "replacement")).await;
        assert!(reply.connected);
        assert!(crate::config::read_secret(handmade).as_deref() == Some(key));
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

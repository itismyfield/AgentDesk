use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use poise::serenity_prelude::ChannelId;
use serde_json::{Map, Value, json};

use super::memento_writer_guard::{WriterClaim, writer_fingerprint};
use super::{
    MemoryBackend, TokenUsage, UNBOUND_MEMORY_ROLE_ID, extract_token_usage,
    runtime_state::{MEMENTO_HTTP_CLIENT, MementoRuntimeConfig, mcp_url},
};
use crate::domain::memory::ResolvedMemorySettings;
use crate::utils::format::normalize_whitespace;

const MEMENTO_PROTOCOL_VERSION: &str = "2025-11-25";
const MEMENTO_CONTEXT_FULL_TOKEN_BUDGET: u64 = 1_000;
#[path = "memento_anchor.rs"]
mod anchor;
#[cfg(any(test, feature = "test-support"))]
pub use anchor::load_session_anchor_prompt;
pub use anchor::{SessionAnchorRequest, load_session_anchor_snapshot};
#[cfg(all(test, unix))]
#[path = "memento_instance_tests.rs"]
mod instance_tests;
#[path = "memento_scope.rs"]
mod scope;
pub use scope::{
    resolve_memento_agent_id, resolve_memento_workspace, resolve_memento_workspace_for_channel,
    sanitize_memento_workspace_segment,
};

#[derive(Clone, Debug)]
struct CachedMcpSession {
    endpoint: String,
    session_id: String,
}

pub struct ToolCallResult {
    pub payload: Value,
    token_usage: TokenUsage,
}

struct ToolCallFailure {
    message: String,
    definitely_not_written: bool,
}

impl From<String> for ToolCallFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            definitely_not_written: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MementoRememberRequest {
    pub content: String,
    pub topic: String,
    pub kind: String,
    pub importance: Option<f64>,
    pub keywords: Vec<String>,
    pub source: Option<String>,
    pub workspace: Option<String>,
    pub global: bool,
    pub channel_id: Option<u64>,
    pub channel_name: Option<String>,
    pub agent_id: Option<String>,
    pub case_id: Option<String>,
    pub goal: Option<String>,
    pub outcome: Option<String>,
    pub phase: Option<String>,
    pub resolution_status: Option<String>,
    pub assertion_status: Option<String>,
    pub context_summary: Option<String>,
}

#[derive(Clone)]
pub struct MementoBackend {
    settings: ResolvedMemorySettings,
    mcp_session: Arc<Mutex<Option<CachedMcpSession>>>,
}

impl MementoBackend {
    pub fn new(settings: ResolvedMemorySettings) -> Self {
        Self {
            settings,
            mcp_session: Arc::new(Mutex::new(None)),
        }
    }

    fn mcp_request(&self, config: &MementoRuntimeConfig) -> reqwest::RequestBuilder {
        MEMENTO_HTTP_CLIENT
            .post(mcp_url(&config.endpoint))
            .header("Authorization", format!("Bearer {}", config.access_key))
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
    }

    fn resolve_workspace(
        &self,
        role_id: &str,
        channel_id: u64,
        channel_name: Option<&str>,
        config: &MementoRuntimeConfig,
    ) -> String {
        resolve_memento_workspace_for_channel(
            role_id,
            channel_id,
            channel_name,
            config
                .workspace_override
                .as_deref()
                .or(self.settings.memory_group.as_deref()),
        )
    }

    fn session_slot(&self) -> std::sync::MutexGuard<'_, Option<CachedMcpSession>> {
        self.mcp_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cached_session_id(&self, endpoint: &str) -> Option<String> {
        self.session_slot()
            .as_ref()
            .filter(|session| session.endpoint == endpoint)
            .map(|session| session.session_id.clone())
    }

    fn clear_session_id(&self, endpoint: &str) {
        self.session_slot()
            .take_if(|session| session.endpoint == endpoint);
    }

    fn capture_session_id(
        &self,
        config: &MementoRuntimeConfig,
        response: &reqwest::Response,
    ) -> Option<String> {
        let session_id = response
            .headers()
            .get("MCP-Session-Id")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())?
            .to_string();
        *self.session_slot() = Some(CachedMcpSession {
            endpoint: config.endpoint.clone(),
            session_id: session_id.clone(),
        });
        Some(session_id)
    }

    async fn initialize_session(&self, config: &MementoRuntimeConfig) -> Result<String, String> {
        let response = self
            .mcp_request(config)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": MEMENTO_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": {
                        "name": "agentdesk",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                }
            }))
            .send()
            .await
            .map_err(|err| format!("memento initialize request failed: {err}"))?;

        let session_id = self.capture_session_id(config, &response);
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|err| format!("memento initialize response read failed: {err}"))?;

        let safe = redact_memento_secret(&text, &config.access_key);
        if !status.is_success() {
            return Err(format!("memento initialize failed with {status}: {safe}"));
        }

        let payload: Value = serde_json::from_str(&text).map_err(|err| {
            format!("memento initialize response decode failed: {err}; body={safe}")
        })?;
        if let Some(error) = payload.get("error") {
            return Err(format!(
                "memento initialize rpc failed: {}",
                render_rpc_error(error)
            ));
        }

        session_id.ok_or_else(|| {
            format!("memento initialize succeeded without MCP-Session-Id header; body={safe}")
        })
    }

    pub async fn verify_connection(endpoint: &str, access_key: &str) -> Result<String, String> {
        let config = MementoRuntimeConfig {
            endpoint: super::runtime_state::normalize_memento_endpoint(endpoint),
            access_key: access_key.trim().to_owned(),
            workspace_override: None,
        };
        let backend = Self::new(ResolvedMemorySettings::default());
        let session = backend.initialize_session(&config).await?;
        let response = (backend
            .mcp_request(&config)
            .header("MCP-Session-Id", session))
        .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
        .send()
        .await
        .map_err(|err| format!("memento tools/list request failed: {err}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        let tools = serde_json::from_str::<Value>(&text).ok();
        let tools = tools
            .as_ref()
            .and_then(|body| body.pointer("/result/tools")?.as_array());
        if status.is_success() && tools.is_some_and(|tools| !tools.is_empty()) {
            return Ok(mcp_url(&config.endpoint));
        }
        let safe = redact_memento_secret(&text, &config.access_key);
        Err(format!("memento tools/list failed with {status}: {safe}"))
    }

    pub async fn ensure_session(&self, config: &MementoRuntimeConfig) -> Result<String, String> {
        if let Some(session_id) = self.cached_session_id(&config.endpoint) {
            return Ok(session_id);
        }
        self.initialize_session(config).await
    }

    pub async fn call_tool(
        &self,
        config: &MementoRuntimeConfig,
        tool_name: &str,
        arguments: Value,
    ) -> Result<ToolCallResult, String> {
        if tool_name == "remember" {
            let root = crate::config::runtime_root()
                .ok_or_else(|| "memento writer requires a runtime root".to_string())?;
            return self
                .remember_guarded(config, arguments, &root.join("state/memento-writer"))
                .await;
        }
        self.call_tool_transport(config, tool_name, arguments, tool_name == "context")
            .await
            .map_err(|error| error.message)
    }

    async fn remember_guarded(
        &self,
        config: &MementoRuntimeConfig,
        arguments: Value,
        receipt_dir: &Path,
    ) -> Result<ToolCallResult, String> {
        let key = writer_fingerprint(
            receipt_dir,
            &config.endpoint,
            &config.access_key,
            &arguments,
        )?;
        let Some(claim) = WriterClaim::acquire(receipt_dir, &key)? else {
            return Ok(ToolCallResult {
                payload: json!({"skipped": true, "reason": "already_stored"}),
                token_usage: TokenUsage::default(),
            });
        };
        if let Err(error) = self.ensure_session(config).await {
            claim.release_before_send()?;
            return Err(error);
        }
        match self
            .call_tool_transport(config, "remember", arguments, false)
            .await
        {
            Ok(result) => {
                claim.complete()?;
                Ok(result)
            }
            Err(error) => {
                if error.definitely_not_written {
                    claim.release_before_send()?;
                }
                Err(error.message)
            }
        }
    }

    async fn call_tool_transport(
        &self,
        config: &MementoRuntimeConfig,
        tool_name: &str,
        arguments: Value,
        retry_session: bool,
    ) -> Result<ToolCallResult, ToolCallFailure> {
        let mut session_id =
            self.ensure_session(config)
                .await
                .map_err(|message| ToolCallFailure {
                    message,
                    definitely_not_written: true,
                })?;

        for attempt in 0..2 {
            let response = self
                .mcp_request(config)
                .header("MCP-Session-Id", session_id.as_str())
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": tool_name,
                        "arguments": arguments.clone(),
                    }
                }))
                .send()
                .await
                .map_err(|err| ToolCallFailure {
                    message: format!("memento {tool_name} request failed: {err}"),
                    definitely_not_written: err.is_connect() || err.is_builder(),
                })?;

            self.capture_session_id(config, &response);

            let status = response.status();
            let text = response
                .text()
                .await
                .map_err(|err| format!("memento {tool_name} response read failed: {err}"))?;

            if !status.is_success() {
                let session_rejected =
                    status == reqwest::StatusCode::UNAUTHORIZED || is_session_error(&text);
                if retry_session && attempt == 0 && session_rejected {
                    self.clear_session_id(&config.endpoint);
                    session_id = self.initialize_session(config).await?;
                    continue;
                }
                let safe = redact_memento_secret(&text, &config.access_key);
                if session_rejected {
                    self.clear_session_id(&config.endpoint);
                }
                return Err(ToolCallFailure {
                    message: format!("memento {tool_name} failed with {status}: {safe}"),
                    definitely_not_written: matches!(
                        status,
                        reqwest::StatusCode::UNAUTHORIZED
                            | reqwest::StatusCode::FORBIDDEN
                            | reqwest::StatusCode::TOO_MANY_REQUESTS
                    ),
                });
            }

            let payload: Value = serde_json::from_str(&text).map_err(|err| {
                let safe = redact_memento_secret(&text, &config.access_key);
                format!("memento {tool_name} response decode failed: {err}; body={safe}")
            })?;

            if let Some(error) = payload.get("error") {
                let detail = render_rpc_error(error);
                if is_session_error(&detail) {
                    self.clear_session_id(&config.endpoint);
                    if retry_session && attempt == 0 {
                        session_id = self.initialize_session(config).await?;
                        continue;
                    }
                }
                return Err(ToolCallFailure {
                    message: format!("memento {tool_name} rpc failed: {detail}"),
                    definitely_not_written: matches!(
                        error.get("code").and_then(Value::as_i64),
                        Some(-32600 | -32601 | -32602 | -32003)
                    ),
                });
            }

            return extract_tool_result(&payload, tool_name).map_err(Into::into);
        }

        Err(format!("memento {tool_name} failed after retrying session initialization").into())
    }

    pub async fn remember(&self, request: MementoRememberRequest) -> Result<TokenUsage, String> {
        for (value, field) in [
            (&request.content, "content"),
            (&request.topic, "topic"),
            (&request.kind, "type"),
        ] {
            if value.trim().is_empty() {
                return Err(format!("memento remember requires non-empty {field}"));
            }
        }

        let config = MementoRuntimeConfig::load()?;
        let channel_id = request.channel_id;
        let channel_name = request.channel_name.as_deref();
        if request.global && request.workspace.is_some() {
            return Err("memento remember cannot combine global=true with workspace".to_string());
        }
        if channel_id == Some(0) {
            return Err(
                "memento remember channel_id must be a non-zero Discord snowflake".to_string(),
            );
        }
        if !request.global
            && request.workspace.is_none()
            && channel_id.is_none()
            && config.workspace_override.is_none()
        {
            return Err(
                "memento remember requires workspace, channel_id, global=true, or MEMENTO_WORKSPACE"
                    .to_string(),
            );
        }
        let agent_id = scope::resolve_remember_agent_id(
            request.agent_id,
            request.global,
            request.workspace.as_deref(),
            channel_id,
            channel_name,
        );
        let workspace = if request.global {
            None
        } else {
            request.workspace.or_else(|| {
                channel_id
                    .map(|channel_id| {
                        self.resolve_workspace(
                            UNBOUND_MEMORY_ROLE_ID,
                            channel_id,
                            channel_name,
                            &config,
                        )
                    })
                    .or_else(|| config.workspace_override.clone())
            })
        };

        let mut args = Map::new();
        if let Some(importance) = request.importance {
            args.insert("importance".to_string(), json!(importance));
        }

        let keywords = request
            .keywords
            .into_iter()
            .map(|value| normalize_whitespace(&value))
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if !keywords.is_empty() {
            args.insert("keywords".to_string(), json!(keywords));
        }

        for (key, value) in [
            ("content", Some(request.content)),
            ("topic", Some(request.topic)),
            ("type", Some(request.kind)),
            ("source", request.source),
            ("workspace", workspace),
            ("agentId", agent_id),
            ("caseId", request.case_id),
            ("goal", request.goal),
            ("outcome", request.outcome),
            ("phase", request.phase),
            ("resolutionStatus", request.resolution_status),
            ("assertionStatus", request.assertion_status),
            ("contextSummary", request.context_summary),
        ] {
            if let Some(value) = value
                .map(|value| normalize_whitespace(&value))
                .filter(|value| !value.is_empty())
            {
                args.insert(key.to_string(), json!(value));
            }
        }

        self.call_tool(&config, "remember", Value::Object(args))
            .await
            .map(|result| result.token_usage)
    }
}

impl MemoryBackend for MementoBackend {}

fn render_rpc_error(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .map(normalize_whitespace)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown rpc error".to_string());
    match error.get("code").and_then(Value::as_i64) {
        Some(code) => format!("{message} (code={code})"),
        None => message,
    }
}

fn redact_memento_secret(body: &str, access_key: &str) -> String {
    let key = access_key.trim();
    if key.len() < 12 {
        return body.to_string();
    }
    body.replace(key, "***redacted-memento-secret***")
}

fn is_session_error(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("session required")
        || message.contains("session not found")
        || message.contains("session expired")
        || message.contains("unauthorized")
        || message.contains("401")
}

fn extract_tool_result(payload: &Value, tool_name: &str) -> Result<ToolCallResult, String> {
    if payload.pointer("/result/isError").and_then(Value::as_bool) == Some(true) {
        return Err(format!("memento {tool_name} returned isError=true"));
    }

    let text = payload
        .pointer("/result/content")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find_map(|item| item.get("text").and_then(Value::as_str))
        })
        .ok_or_else(|| {
            format!("memento {tool_name} response missing result.content[0].text: {payload}")
        })?;
    let parsed: Value = serde_json::from_str(text).map_err(|err| {
        format!("memento {tool_name} content decode failed: {err}; content={text}")
    })?;
    if parsed.get("success").and_then(Value::as_bool) == Some(false) {
        let error = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("unknown tool error");
        return Err(format!("memento {tool_name} tool failed: {error}"));
    }
    Ok(ToolCallResult {
        token_usage: extract_token_usage(payload)
            .or_else(|| extract_token_usage(&parsed))
            .unwrap_or_default(),
        payload: parsed,
    })
}

#[cfg(test)]
mod backend_tests {
    use super::*;
    use crate::services::memory::CaptureRequest;
    use crate::services::provider::ProviderKind;

    #[tokio::test]
    async fn automatic_turn_capture_never_reaches_memento_writers() {
        let backend = MementoBackend::new(ResolvedMemorySettings {
            backend: crate::domain::memory::MemoryBackendKind::Memento,
            ..ResolvedMemorySettings::default()
        });

        let capture = backend
            .capture(CaptureRequest {
                provider: ProviderKind::Codex,
                role_id: "project-agentdesk".to_string(),
                channel_id: 42,
                session_id: "provider-session".to_string(),
                user_text: "u".repeat(2_500),
                assistant_text: "a".repeat(2_500),
            })
            .await;
        assert!(capture.skipped, "automatic persistence must stay disabled");
        assert!(
            capture.warnings.is_empty(),
            "policy skip is not a transport/runtime failure"
        );
        assert!(
            capture.token_usage.is_zero(),
            "a skipped writer must not report an MCP call"
        );
    }
}

#[cfg(test)]
#[path = "memento_writer_tests.rs"]
mod writer_tests;

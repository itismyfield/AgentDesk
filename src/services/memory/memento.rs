use std::{
    path::Path,
    sync::{Arc, LazyLock, Mutex, RwLock, RwLockWriteGuard},
    time::{Duration, SystemTime},
};

use poise::serenity_prelude::ChannelId;
use serde_json::{Map, Value, json};

use super::memento_writer_guard::{WriterClaim, writer_fingerprint};
use super::{
    MemoryBackend, TokenUsage, UNBOUND_MEMORY_ROLE_ID, extract_token_usage,
    memento_throttle::{
        note_memento_dedup_hit, note_memento_remote_call, note_memento_tool_request,
    },
};
use crate::domain::memory::{MemoryBackendKind, ResolvedMemorySettings};
use crate::runtime_layout;
use crate::utils::format::normalize_whitespace;

const MEMENTO_PROTOCOL_VERSION: &str = "2025-11-25";
const MEMENTO_CONTEXT_FULL_TOKEN_BUDGET: u64 = 1_000;
const MEMENTO_MCP_PATH: &str = "/mcp";
const MEMENTO_HEALTH_PATH: &str = "/health";
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const FAILURE_THRESHOLD: u8 = 3;
const BACKOFF_DURATION: Duration = Duration::from_secs(5 * 60);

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

static MEMENTO_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(reqwest::Client::new);
static MEMENTO_HEALTH: LazyLock<RwLock<ExternalMemoryBackendState>> =
    LazyLock::new(Default::default);

fn normalize_memento_endpoint(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    trimmed
        .strip_suffix(MEMENTO_MCP_PATH)
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

fn mcp_url(endpoint: &str) -> String {
    format!(
        "{}{}",
        normalize_memento_endpoint(endpoint),
        MEMENTO_MCP_PATH
    )
}

#[derive(Clone, Debug)]
struct CachedMcpSession {
    endpoint: String,
    session_id: String,
}

#[derive(Clone)]
struct MementoRuntimeConfig {
    endpoint: String,
    access_key: String,
    workspace_override: Option<String>,
}

impl MementoRuntimeConfig {
    fn load() -> Result<Self, String> {
        if crate::config::test_instance::requested() {
            return Err("Memento is unavailable in a test instance".to_string());
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Ok(config) = TEST_MEMENTO_CONFIG.try_with(Clone::clone) {
            return Ok(config);
        }
        let root = crate::config::runtime_root().ok_or_else(|| {
            "AGENTDESK runtime root is unavailable; skipping memento backend".to_string()
        })?;
        Self::from_mcp(&runtime_layout::load_memory_backend(&root).mcp)
    }

    fn from_mcp(mcp: &crate::config::McpMemoryConfig) -> Result<Self, String> {
        let endpoint = normalize_memento_endpoint(&mcp.endpoint);
        if endpoint.is_empty() {
            return Err("memento endpoint is not configured; skipping memento backend".to_string());
        }
        let access_key_env = mcp.access_key_env.trim();
        if access_key_env.is_empty() {
            return Err(
                "memento access key env is not configured; skipping memento backend".to_string(),
            );
        }
        let access_key = env_var_value(access_key_env)
            .ok_or_else(|| format!("{access_key_env} is not set; skipping memento backend"))?;
        Ok(Self {
            endpoint,
            access_key,
            workspace_override: env_var_value("MEMENTO_WORKSPACE"),
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
tokio::task_local! {
    static TEST_MEMENTO_CONFIG: MementoRuntimeConfig;
}

#[cfg(any(test, feature = "test-support"))]
pub async fn with_memento_test_endpoint<T>(
    endpoint: String,
    run: impl std::future::Future<Output = T>,
) -> T {
    TEST_MEMENTO_CONFIG
        .scope(
            MementoRuntimeConfig {
                endpoint,
                access_key: "fixture-only".into(),
                workspace_override: None,
            },
            run,
        )
        .await
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExternalMemoryBackendState {
    pub configured: bool,
    pub active: bool,
    pub consecutive_failures: u8,
    pub backoff_until: Option<SystemTime>,
    pub last_checked_at: Option<SystemTime>,
    pub last_error: Option<String>,
}

impl ExternalMemoryBackendState {
    fn active_at(last_checked_at: Option<SystemTime>) -> Self {
        Self {
            configured: true,
            active: true,
            last_checked_at,
            ..Self::default()
        }
    }

    fn summary(&self) -> String {
        if !self.configured {
            return "memento=unconfigured".to_string();
        }
        if self.active {
            if self.consecutive_failures == 0 {
                return "memento=active".to_string();
            }
            return format!("memento=active(failures={})", self.consecutive_failures);
        }
        format!(
            "memento=backoff(failures={}, until={})",
            self.consecutive_failures,
            self.backoff_until
                .map(|value| {
                    chrono::DateTime::<chrono::Utc>::from(value)
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                })
                .unwrap_or_else(|| "unknown".to_string())
        )
    }

    fn sync_configured(&mut self, configured: bool) {
        if !configured {
            *self = Self::default();
        } else if !self.configured {
            *self = Self::active_at(None);
        }
    }

    fn apply_probe(&mut self, outcome: Option<Result<(), String>>, now: SystemTime) {
        match outcome {
            None => {
                *self = Self {
                    last_checked_at: Some(now),
                    ..Self::default()
                }
            }
            Some(Ok(())) => *self = Self::active_at(Some(now)),
            Some(Err(error)) => {
                let failures = self.consecutive_failures.saturating_add(1);
                let in_backoff = failures >= FAILURE_THRESHOLD;
                self.configured = true;
                self.active = !in_backoff;
                self.consecutive_failures = failures;
                self.backoff_until = if in_backoff {
                    now.checked_add(BACKOFF_DURATION)
                } else {
                    None
                };
                self.last_checked_at = Some(now);
                self.last_error = Some(error);
            }
        }
    }
}

fn memento_health_write() -> RwLockWriteGuard<'static, ExternalMemoryBackendState> {
    MEMENTO_HEALTH
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn memento_health_snapshot() -> ExternalMemoryBackendState {
    let configured_now = MementoRuntimeConfig::load().is_ok();
    {
        let state = MEMENTO_HEALTH
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.configured == configured_now {
            return state.clone();
        }
    }
    let mut state = memento_health_write();
    state.sync_configured(configured_now);
    state.clone()
}

pub fn backend_state(kind: MemoryBackendKind) -> Option<ExternalMemoryBackendState> {
    match kind {
        MemoryBackendKind::File => None,
        MemoryBackendKind::Memento => Some(memento_health_snapshot()),
    }
}

pub fn backend_is_active(kind: MemoryBackendKind) -> bool {
    match kind {
        MemoryBackendKind::File => true,
        MemoryBackendKind::Memento => memento_health_snapshot().active,
    }
}

async fn probe_memento(config: MementoRuntimeConfig) -> Result<(), String> {
    let mut request = MEMENTO_HTTP_CLIENT
        .get(format!("{}{MEMENTO_HEALTH_PATH}", config.endpoint))
        .timeout(HEALTH_PROBE_TIMEOUT)
        .header("Authorization", format!("Bearer {}", config.access_key))
        .header("Accept", "application/json");
    if let Some(workspace) = config.workspace_override {
        request = request.header(
            "X-Memento-Workspace",
            reqwest::header::HeaderValue::from_str(&workspace)
                .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("default")),
        );
    }
    match request.send().await {
        Ok(response) if response.status().is_success() => Ok(()),
        Ok(response) => Err(format!(
            "memento health probe failed with {}",
            response.status()
        )),
        Err(err) => Err(format!("memento health probe request failed: {err}")),
    }
}

pub async fn refresh_backend_health(reason: &str) -> ExternalMemoryBackendState {
    let config = MementoRuntimeConfig::load().ok();
    let configured_at_start = config.is_some();
    memento_health_write().sync_configured(configured_at_start);

    let outcome = match config {
        Some(config) => Some(probe_memento(config).await),
        None => None,
    };
    let now = SystemTime::now();

    let configured_now = MementoRuntimeConfig::load().is_ok();
    let snapshot = {
        let mut state = memento_health_write();
        if configured_now != configured_at_start {
            state.sync_configured(configured_now);
            tracing::info!(
                "[memory] {} discarded stale memento probe (configured flipped {} -> {})",
                reason,
                configured_at_start,
                configured_now,
            );
        } else {
            state.apply_probe(outcome, now);
        }
        state.clone()
    };

    tracing::info!("[memory] {} health refresh: {}", reason, snapshot.summary());

    snapshot
}

struct ToolCallResult {
    payload: Value,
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
        let mut guard = self.session_slot();
        if guard
            .as_ref()
            .is_some_and(|session| session.endpoint == endpoint)
        {
            *guard = None;
        }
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
        // #2049 Finding 12: do *not* include `accessKey` in the JSON-RPC body.
        // Authentication is already carried by the `Authorization: Bearer`
        // header in `mcp_request`; duplicating the secret in the body means
        // any reverse-proxy / access-log / error echo that captures the body
        // leaks the credential into tracing logs and (via warnings) into
        // user-facing turn results. Keep the body free of long-lived secrets.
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

        if !status.is_success() {
            let safe = redact_memento_secret(&text, &config.access_key);
            return Err(format!("memento initialize failed with {status}: {safe}"));
        }

        let payload: Value = serde_json::from_str(&text).map_err(|err| {
            let safe = redact_memento_secret(&text, &config.access_key);
            format!("memento initialize response decode failed: {err}; body={safe}")
        })?;
        if let Some(error) = payload.get("error") {
            return Err(format!(
                "memento initialize rpc failed: {}",
                render_rpc_error(error)
            ));
        }

        session_id.ok_or_else(|| {
            let safe = redact_memento_secret(&text, &config.access_key);
            format!("memento initialize succeeded without MCP-Session-Id header; body={safe}")
        })
    }

    async fn ensure_session(&self, config: &MementoRuntimeConfig) -> Result<String, String> {
        if let Some(session_id) = self.cached_session_id(&config.endpoint) {
            return Ok(session_id);
        }
        self.initialize_session(config).await
    }

    async fn call_tool(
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
        self.call_tool_transport(config, tool_name, arguments, true)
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
            note_memento_dedup_hit("remember");
            return Ok(ToolCallResult {
                payload: json!({"skipped": true, "reason": "already_stored"}),
                token_usage: TokenUsage::default(),
            });
        };
        // Initialization cannot have written a fragment. Release only here;
        // any error after dispatch has an ambiguous commit outcome.
        if let Err(error) = self.ensure_session(config).await {
            claim.release_before_send()?;
            return Err(error);
        }
        note_memento_remote_call("remember");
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
                    // Connect failures happen before the HTTP request is sent.
                    // Timeouts and response failures remain ambiguous.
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
                    // Explicit authentication/authorization/rate rejection occurs
                    // before tool execution. Do not permanently poison a new fact.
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
                    // Standard dispatch/parameter errors and Memento's documented
                    // SYMBOLIC_POLICY_VIOLATION (-32003) reject storage before
                    // mutation. Unknown application errors remain ambiguous.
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
        if request.content.trim().is_empty() {
            return Err("memento remember requires non-empty content".to_string());
        }
        if request.topic.trim().is_empty() {
            return Err("memento remember requires non-empty topic".to_string());
        }
        if request.kind.trim().is_empty() {
            return Err("memento remember requires non-empty type".to_string());
        }

        let config = MementoRuntimeConfig::load()?;
        let MementoRememberRequest {
            content,
            topic,
            kind,
            importance,
            keywords,
            source,
            workspace,
            global,
            channel_id,
            channel_name,
            agent_id,
            case_id,
            goal,
            outcome,
            phase,
            resolution_status,
            assertion_status,
            context_summary,
        } = request;
        let normalized_content = normalize_whitespace(&content);
        let normalized_topic = normalize_whitespace(&topic);
        let normalized_kind = normalize_whitespace(&kind);
        if global && workspace.is_some() {
            return Err("memento remember cannot combine global=true with workspace".to_string());
        }
        if matches!(channel_id, Some(0)) {
            return Err(
                "memento remember channel_id must be a non-zero Discord snowflake".to_string(),
            );
        }
        if !global
            && workspace.is_none()
            && channel_id.is_none()
            && config.workspace_override.is_none()
        {
            return Err(
                "memento remember requires workspace, channel_id, global=true, or MEMENTO_WORKSPACE"
                    .to_string(),
            );
        }
        let agent_id = scope::resolve_remember_agent_id(
            agent_id,
            global,
            workspace.as_deref(),
            channel_id,
            channel_name.as_deref(),
        );
        let resolved_workspace = if global {
            None
        } else {
            workspace.or_else(|| {
                channel_id
                    .map(|channel_id| {
                        self.resolve_workspace(
                            UNBOUND_MEMORY_ROLE_ID,
                            channel_id,
                            channel_name.as_deref(),
                            &config,
                        )
                    })
                    .or_else(|| config.workspace_override.clone())
            })
        };
        note_memento_tool_request("remember");

        let mut args = Map::new();
        args.insert("content".to_string(), json!(normalized_content));
        args.insert("topic".to_string(), json!(normalized_topic));
        args.insert("type".to_string(), json!(normalized_kind));
        if let Some(importance) = importance {
            args.insert("importance".to_string(), json!(importance));
        }

        let keywords = keywords
            .into_iter()
            .map(|value| normalize_whitespace(&value))
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>();
        if !keywords.is_empty() {
            args.insert("keywords".to_string(), json!(keywords));
        }

        for (key, value) in [
            ("source", source),
            ("workspace", resolved_workspace),
            ("agentId", agent_id),
            ("caseId", case_id),
            ("goal", goal),
            ("outcome", outcome),
            ("phase", phase),
            ("resolutionStatus", resolution_status),
            ("assertionStatus", assertion_status),
            ("contextSummary", context_summary),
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

fn env_var_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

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

/// #2049 Finding 12: replace any occurrence of the live memento access key
/// with a fixed placeholder before the value lands in error logs / user-facing
/// warnings. Short access keys (<12 chars, which would over-match) are passed
/// through unchanged.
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
    if payload
        .get("result")
        .and_then(|result| result.get("isError"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Err(format!("memento {tool_name} returned isError=true"));
    }

    let text = payload
        .get("result")
        .and_then(|result| result.get("content"))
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
    if parsed
        .get("success")
        .and_then(Value::as_bool)
        .map(|success| !success)
        .unwrap_or(false)
    {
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
    use crate::services::memory::{CaptureRequest, ReflectRequest};
    use crate::services::provider::ProviderKind;

    #[tokio::test]
    async fn automatic_turn_capture_and_transcript_reflect_never_reach_memento_writers() {
        let backend = MementoBackend::new(ResolvedMemorySettings {
            backend: crate::domain::memory::MemoryBackendKind::Memento,
            ..ResolvedMemorySettings::default()
        });

        // These payloads cross both truncation boundaries that previously
        // yielded 1,003-character episodes and 303-character reflect rows.
        let capture = backend
            .capture(CaptureRequest {
                provider: ProviderKind::Codex,
                role_id: "project-agentdesk".to_string(),
                channel_id: 42,
                session_id: "provider-session".to_string(),
                dispatch_id: None,
                user_text: "u".repeat(2_500),
                assistant_text: "a".repeat(2_500),
            })
            .await;
        let reflect = backend
            .reflect(ReflectRequest {
                provider: ProviderKind::Codex,
                role_id: "project-agentdesk".to_string(),
                channel_id: 42,
                channel_name: Some("agentdesk".to_string()),
                session_id: "provider-session".to_string(),
                reason: crate::services::memory::SessionEndReason::IdleExpiry,
                transcript: "[Assistant]: progress update\n".repeat(40),
            })
            .await;

        for result in [capture, reflect] {
            assert!(result.skipped, "automatic persistence must stay disabled");
            assert!(
                result.warnings.is_empty(),
                "policy skip is not a transport/runtime failure"
            );
            assert!(
                result.token_usage.is_zero(),
                "a skipped writer must not report an MCP call"
            );
        }
    }
}

#[cfg(test)]
#[path = "memento_writer_tests.rs"]
mod writer_tests;

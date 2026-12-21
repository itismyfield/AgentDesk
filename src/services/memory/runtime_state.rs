use std::sync::{LazyLock, RwLock, RwLockWriteGuard};
use std::time::{Duration, SystemTime};

use crate::domain::memory::MemoryBackendKind;
use crate::runtime_layout;

const MEMENTO_MCP_PATH: &str = "/mcp";
const MEMENTO_HEALTH_PATH: &str = "/health";
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const FAILURE_THRESHOLD: u8 = 3;
const BACKOFF_DURATION: Duration = Duration::from_secs(5 * 60);

pub(super) static MEMENTO_HTTP_CLIENT: LazyLock<reqwest::Client> =
    LazyLock::new(reqwest::Client::new);
static MEMENTO_HEALTH: LazyLock<RwLock<ExternalMemoryBackendState>> =
    LazyLock::new(Default::default);

pub(super) fn normalize_memento_endpoint(endpoint: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    trimmed
        .strip_suffix(MEMENTO_MCP_PATH)
        .unwrap_or(trimmed)
        .trim_end_matches('/')
        .to_string()
}

pub(super) fn mcp_url(endpoint: &str) -> String {
    format!(
        "{}{}",
        normalize_memento_endpoint(endpoint),
        MEMENTO_MCP_PATH
    )
}

#[derive(Clone)]
pub(super) struct MementoRuntimeConfig {
    pub(super) endpoint: String,
    pub(super) access_key: String,
    pub(super) workspace_override: Option<String>,
}

impl MementoRuntimeConfig {
    pub(super) fn load() -> Result<Self, String> {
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

    pub(super) fn from_mcp(mcp: &crate::config::McpMemoryConfig) -> Result<Self, String> {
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

pub(super) async fn probe_memento(config: MementoRuntimeConfig) -> Result<(), String> {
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

fn env_var_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

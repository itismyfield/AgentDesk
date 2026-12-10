use std::sync::{LazyLock, RwLock};
use std::time::{Duration, SystemTime};

use super::memento::endpoint::normalize_memento_endpoint;
use crate::domain::memory::MemoryBackendKind;
use crate::runtime_layout::{self, McpMemoryBackendConfig};

const MEMENTO_HEALTH_PATH: &str = "/health";
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const FAILURE_THRESHOLD: u8 = 3;
const BACKOFF_DURATION: Duration = Duration::from_secs(5 * 60);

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
    fn seeded_active() -> Self {
        Self {
            configured: true,
            active: true,
            consecutive_failures: 0,
            backoff_until: None,
            last_checked_at: None,
            last_error: None,
        }
    }

    fn unconfigured() -> Self {
        Self::default()
    }

    pub(crate) fn summary(&self, label: &str) -> String {
        if !self.configured {
            return format!("{label}=unconfigured");
        }
        if self.active {
            if self.consecutive_failures == 0 {
                return format!("{label}=active");
            }
            return format!("{label}=active(failures={})", self.consecutive_failures);
        }
        format!(
            "{label}=backoff(failures={}, until={})",
            self.consecutive_failures,
            self.backoff_until
                .map(|value| {
                    chrono::DateTime::<chrono::Utc>::from(value)
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                })
                .unwrap_or_else(|| "unknown".to_string())
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryBackendRuntimeSnapshot {
    pub memento: ExternalMemoryBackendState,
}

#[derive(Clone, Debug, Default)]
struct MemoryBackendRuntimeState {
    memento: ExternalMemoryBackendState,
}

static MEMORY_BACKEND_STATE: LazyLock<RwLock<MemoryBackendRuntimeState>> =
    LazyLock::new(|| RwLock::new(MemoryBackendRuntimeState::default()));

#[derive(Clone, Debug)]
struct MementoRuntimeConfig {
    endpoint: String,
    access_key: String,
    workspace: Option<String>,
}

enum ProbeOutcome {
    Unconfigured,
    Success,
    Failure(String),
}

fn lock_write() -> std::sync::RwLockWriteGuard<'static, MemoryBackendRuntimeState> {
    MEMORY_BACKEND_STATE
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// #2049 Finding 14: hot-path readers (every turn's recall) acquire the
/// read-side lock so they don't serialize behind sync/refresh writers. The
/// `configured` mismatch correction is handled lazily — if the cached state
/// disagrees with the latest config we upgrade to the write side in `snapshot`.
fn lock_read() -> std::sync::RwLockReadGuard<'static, MemoryBackendRuntimeState> {
    MEMORY_BACKEND_STATE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn runtime_memory_backend_config() -> Option<runtime_layout::MemoryBackendConfig> {
    crate::config::runtime_root().map(|root| runtime_layout::load_memory_backend(&root))
}

fn env_var_value(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn memento_runtime_config() -> Option<MementoRuntimeConfig> {
    if crate::config::test_instance::requested() {
        return None;
    }
    memento_runtime_config_from(&runtime_memory_backend_config()?.mcp)
}

fn memento_runtime_config_from(mcp: &McpMemoryBackendConfig) -> Option<MementoRuntimeConfig> {
    let endpoint = normalize_memento_endpoint(&mcp.endpoint);
    let access_key_env = mcp.access_key_env.trim().to_string();
    if endpoint.is_empty() || access_key_env.is_empty() {
        return None;
    }
    let access_key = env_var_value(&access_key_env)?;
    Some(MementoRuntimeConfig {
        endpoint: endpoint.trim_end_matches('/').to_string(),
        access_key,
        workspace: env_var_value("MEMENTO_WORKSPACE"),
    })
}

fn sync_configured_backends(state: &mut MemoryBackendRuntimeState) {
    sync_backend_slot(&mut state.memento, memento_runtime_config().is_some());
}

fn sync_backend_slot(slot: &mut ExternalMemoryBackendState, configured: bool) {
    if configured {
        if !slot.configured {
            *slot = ExternalMemoryBackendState::seeded_active();
        } else {
            slot.configured = true;
        }
    } else {
        *slot = ExternalMemoryBackendState::unconfigured();
    }
}

fn apply_probe_outcome(
    slot: &mut ExternalMemoryBackendState,
    outcome: ProbeOutcome,
    now: SystemTime,
) {
    match outcome {
        ProbeOutcome::Unconfigured => {
            *slot = ExternalMemoryBackendState {
                last_checked_at: Some(now),
                ..ExternalMemoryBackendState::unconfigured()
            };
        }
        ProbeOutcome::Success => {
            *slot = ExternalMemoryBackendState {
                configured: true,
                active: true,
                consecutive_failures: 0,
                backoff_until: None,
                last_checked_at: Some(now),
                last_error: None,
            };
        }
        ProbeOutcome::Failure(error) => {
            let failures = slot.consecutive_failures.saturating_add(1);
            let in_backoff = failures >= FAILURE_THRESHOLD;
            slot.configured = true;
            slot.active = !in_backoff;
            slot.consecutive_failures = failures;
            slot.backoff_until = if in_backoff {
                now.checked_add(BACKOFF_DURATION)
            } else {
                None
            };
            slot.last_checked_at = Some(now);
            slot.last_error = Some(error);
        }
    }
}

async fn probe_memento() -> ProbeOutcome {
    match memento_runtime_config() {
        Some(config) => probe_memento_config(config).await,
        None => ProbeOutcome::Unconfigured,
    }
}

async fn probe_memento_config(config: MementoRuntimeConfig) -> ProbeOutcome {
    let client = match reqwest::Client::builder()
        .timeout(HEALTH_PROBE_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            return ProbeOutcome::Failure(format!("memento health client build failed: {err}"));
        }
    };

    let request = client
        .get(format!("{}{}", config.endpoint, MEMENTO_HEALTH_PATH))
        .header("Authorization", format!("Bearer {}", config.access_key))
        .header("Accept", "application/json")
        .build();

    let response = match request {
        Ok(request) => {
            let mut request = reqwest::Request::try_from(request).expect("request conversion");
            if let Some(workspace) = config.workspace.filter(|value| !value.is_empty()) {
                request.headers_mut().insert(
                    "X-Memento-Workspace",
                    reqwest::header::HeaderValue::from_str(&workspace)
                        .unwrap_or_else(|_| reqwest::header::HeaderValue::from_static("default")),
                );
            }
            client.execute(request).await
        }
        Err(err) => Err(err),
    };

    match response {
        Ok(response) if response.status().is_success() => ProbeOutcome::Success,
        Ok(response) => ProbeOutcome::Failure(format!(
            "memento health probe failed with {}",
            response.status()
        )),
        Err(err) => ProbeOutcome::Failure(format!("memento health probe request failed: {err}")),
    }
}

pub(crate) fn snapshot() -> MemoryBackendRuntimeSnapshot {
    // #2049 Finding 14: try the read-side first so concurrent hot-path callers
    // don't serialize on a write lock. Only upgrade to write when the cached
    // `configured` slot disagrees with the latest runtime config.
    let configured_now = memento_runtime_config().is_some();
    {
        let state = lock_read();
        if state.memento.configured == configured_now {
            return MemoryBackendRuntimeSnapshot {
                memento: state.memento.clone(),
            };
        }
    }
    let mut state = lock_write();
    sync_configured_backends(&mut state);
    MemoryBackendRuntimeSnapshot {
        memento: state.memento.clone(),
    }
}

pub fn backend_state(kind: MemoryBackendKind) -> Option<ExternalMemoryBackendState> {
    match kind {
        MemoryBackendKind::File => None,
        MemoryBackendKind::Memento => Some(snapshot().memento),
    }
}

pub fn backend_is_active(kind: MemoryBackendKind) -> bool {
    match kind {
        MemoryBackendKind::File => true,
        MemoryBackendKind::Memento => snapshot().memento.active,
    }
}

pub async fn refresh_backend_health(reason: &str) -> MemoryBackendRuntimeSnapshot {
    // #2049 Finding 14: capture `configured` at the start of the refresh so
    // we can detect a config change that landed between the probe and the
    // apply, and avoid resurrecting a dropped backend with a stale probe.
    let configured_at_start = memento_runtime_config().is_some();
    {
        let mut state = lock_write();
        sync_configured_backends(&mut state);
    }

    let memento_outcome = probe_memento().await;
    let now = SystemTime::now();

    let snapshot = {
        let configured_now = memento_runtime_config().is_some();
        let mut state = lock_write();
        if configured_now != configured_at_start {
            // Config flipped under us during the probe. Discard the stale
            // outcome and re-sync from the latest config.
            let _ = memento_outcome;
            sync_configured_backends(&mut state);
            tracing::info!(
                "[memory] {} discarded stale memento probe (configured flipped {} -> {})",
                reason,
                configured_at_start,
                configured_now,
            );
        } else {
            apply_probe_outcome(&mut state.memento, memento_outcome, now);
        }
        MemoryBackendRuntimeSnapshot {
            memento: state.memento.clone(),
        }
    };

    tracing::info!(
        "[memory] {} health refresh: {}",
        reason,
        snapshot.memento.summary("memento")
    );

    snapshot
}

#[cfg(all(test, unix))]
mod instance_tests {
    use super::*;

    #[test]
    fn memento_health_probe_keeps_subpath_and_strips_mcp_suffix() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let key = "I8705_SYNTHETIC_MEMENTO_KEY";
        let _key = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            key,
            std::ffi::OsStr::new("fixture-only"),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let app =
                axum::Router::new().route("/base/health", axum::routing::get(|| async { "ok" }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let mcp = McpMemoryBackendConfig {
                endpoint: format!(" http://{addr}/base/mcp/ "),
                access_key_env: key.into(),
            };
            let config = memento_runtime_config_from(&mcp).unwrap();
            assert!(matches!(
                probe_memento_config(config).await,
                ProbeOutcome::Success
            ));
            server.abort();
        });
    }

    #[test]
    fn test_instance_memento_startup_probe_never_connects_after_configuration_drift() {
        super::super::memento::instance_tests::with_configured_memento(
            concat!(
                module_path!(),
                "::test_instance_memento_startup_probe_never_connects_after_configuration_drift"
            ),
            |listener, _root| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                assert!(matches!(
                    runtime.block_on(probe_memento()),
                    ProbeOutcome::Unconfigured
                ));
                let snapshot = runtime.block_on(refresh_backend_health("synthetic-startup"));
                assert!(!snapshot.memento.configured);
                assert!(!snapshot.memento.active);
                assert_eq!(
                    listener.accept().unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
            },
        );
    }
}

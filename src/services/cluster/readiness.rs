//! Fresh local execution evidence. Heartbeats publish this snapshot without
//! extending its lifetime; an online registry row is not execution readiness.
use crate::services::provider::ProviderRuntimeExt;
use crate::services::session_forwarding::probe::ProbeError;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::Config;
use crate::domain::provider_auth_profile::ProviderAuthProfileDef;
use crate::services::{platform, provider::ProviderKind, provider_auth, provider_auth_profile};

const PROBE_TTL_MS: i64 = 120_000;
const POLLER_TTL_MS: i64 = 30_000;
const NOTIFIED_POLLER_TTL_MS: i64 = 60_000 + POLLER_TTL_MS;
const NOTIFIED_POLLER: &str = "intake_poller_pg_wakeup";
// Refresh four times within the readiness TTL without extending stale evidence.
const PROBE_INTERVAL: Duration = Duration::from_millis(PROBE_TTL_MS as u64 / 4);
static SNAPSHOT: LazyLock<RwLock<Option<ExecutionProbe>>> = LazyLock::new(|| RwLock::new(None));
static POLLERS: LazyLock<RwLock<BTreeMap<String, i64>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));
pub fn boot_id() -> String {
    crate::services::process_boot::initialize().id.clone()
}

mod execution_probe {
    use super::*;

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct ProviderEvidence {
        #[serde(default)]
        pub cli_installed: bool,
        pub cli_usable: bool,
        pub version: Option<String>,
        pub failure: Option<String>,
        pub credential_profiles: BTreeMap<String, bool>,
        // Credential metadata is evidence of configuration, not successful remote
        // authentication or available quota. Neither is fabricated from presence.
        pub authentication_verified: bool,
        pub quota_verified: bool,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct ExecutionProbe {
        pub schema: u32,
        pub boot_id: String,
        pub observed_at_ms: i64,
        pub expires_at_ms: i64,
        pub os: String,
        pub arch: String,
        #[serde(serialize_with = "crate::config::RuntimeProfile::serialize_registry")]
        pub runtime_profile: crate::config::RuntimeProfile,
        pub release: Value,
        #[cfg(not(any(test, feature = "test-support")))]
        pub(crate) providers: BTreeMap<String, ProviderEvidence>,
        #[cfg(any(test, feature = "test-support"))]
        pub providers: BTreeMap<String, ProviderEvidence>,
        pub tools: BTreeMap<String, bool>,
        pub repositories: BTreeMap<String, bool>,
        pub backends: Vec<String>,
        pub disk_free_bytes: Option<u64>,
    }
}

#[cfg(not(any(test, feature = "test-support")))]
pub(crate) use execution_probe::{ExecutionProbe, ProviderEvidence};
#[cfg(any(test, feature = "test-support"))]
pub use execution_probe::{ExecutionProbe, ProviderEvidence};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct ReadinessReport {
    pub eligible: bool,
    pub reasons: Vec<String>,
}

pub(crate) fn evidence(node: &Value, now: i64) -> Result<ExecutionProbe, &'static str> {
    published_probe(&node["capabilities"], now)
}

fn published_probe(capabilities: &Value, now: i64) -> Result<ExecutionProbe, &'static str> {
    let probe: ExecutionProbe = capabilities
        .get("execution_readiness")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or("execution_evidence_missing")?;
    if probe.schema != 1 || probe.boot_id.is_empty() {
        return Err("execution_evidence_protocol");
    }
    if !probe_is_fresh(&probe, now) {
        return Err("execution_evidence_stale");
    }
    Ok(probe)
}

fn probe_is_fresh(probe: &ExecutionProbe, now: i64) -> bool {
    probe.observed_at_ms <= now.saturating_add(5_000)
        && probe.expires_at_ms > now
        && probe.expires_at_ms.saturating_sub(probe.observed_at_ms) <= PROBE_TTL_MS
}

fn provider_reasons(provider: Option<&ProviderEvidence>, profile: &str) -> Vec<String> {
    let Some(provider) = provider else {
        return vec!["provider_not_probed".into()];
    };
    let mut reasons = Vec::new();
    if !provider.cli_usable {
        reasons.push("provider_cli_unavailable".into());
    }
    if provider.credential_profiles.get(profile) != Some(&true) {
        reasons.push("provider_credentials_missing".into());
    }
    reasons
}

/// A provider whose registry auth spec names nothing to detect can never report
/// credentials, so their absence does not block it from serving a gateway.
fn gateway_provider_reasons(
    evidence: Option<&ProviderEvidence>,
    provider: &ProviderKind,
    profile: &str,
) -> Vec<String> {
    let mut reasons = provider_reasons(evidence, profile);
    if provider.registry_entry().is_some_and(|entry| {
        entry.auth.credential_paths.is_empty()
            && entry.auth.env_keys.is_empty()
            && entry.auth.auth_check_argv.is_none()
    }) {
        reasons.retain(|reason| reason != "provider_credentials_missing");
    }
    reasons
}

/// A gateway must be able to accept local execution before its intake poller starts.
pub async fn gateway_execution_reasons(provider: &ProviderKind) -> Vec<String> {
    let now = chrono::Utc::now().timestamp_millis();
    let profile = expected_auth_profile(provider.as_str(), "", "");
    if let Some(reasons) = SNAPSHOT.read().ok().and_then(|snapshot| {
        snapshot
            .as_ref()
            .filter(|p| probe_is_fresh(p, now))
            .map(|p| {
                gateway_provider_reasons(p.providers.get(provider.as_str()), provider, &profile)
            })
    }) {
        return reasons;
    }

    // Gateway startup can race the first registry probe. Check just this provider.
    let provider = provider.clone();
    tokio::task::spawn_blocking(move || {
        let catalog = provider_auth_profile::queries::provider_auth_catalog();
        gateway_provider_reasons(
            collect_provider(&provider, &catalog).as_ref(),
            &provider,
            &profile,
        )
    })
    .await
    .unwrap_or_else(|_| vec!["execution_evidence_unavailable".into()])
}

/// The first online peer whose fresh published evidence can execute this
/// provider's gateway and advertises the same token hash.
pub fn gateway_capable_peer<'a>(
    nodes: &'a [Value],
    self_instance_id: &str,
    provider: &ProviderKind,
    token_hash: &str,
) -> Option<&'a str> {
    let now = chrono::Utc::now().timestamp_millis();
    let profile = expected_auth_profile(provider.as_str(), "", "");
    nodes.iter().find_map(|node| {
        let id = node.get("instance_id").and_then(Value::as_str)?;
        if id == self_instance_id || node["status"].as_str() != Some("online") {
            return None;
        }
        let capabilities = &node["capabilities"];
        let candidates = &capabilities["discord_gateway_candidates"][provider.as_str()];
        let capable = match (candidates.as_array(), published_probe(capabilities, now)) {
            (Some(tokens), _)
                if !tokens
                    .iter()
                    .any(|token| token.as_str() == Some(token_hash)) =>
            {
                false
            }
            (Some(_), Ok(probe)) => {
                gateway_provider_reasons(probe.providers.get(provider.as_str()), provider, &profile)
                    .is_empty()
            }
            _ => {
                // Keep the previous token and probe together until this boot
                // publishes its own evidence. Preserve the original expiry.
                let previous = &capabilities["discord_gateway_restart"];
                previous["discord_gateway_candidates"][provider.as_str()]
                    .as_array()
                    .is_some_and(|tokens| {
                        tokens
                            .iter()
                            .any(|token| token.as_str() == Some(token_hash))
                    })
                    && published_probe(previous, now).is_ok_and(|probe| {
                        gateway_provider_reasons(
                            probe.providers.get(provider.as_str()),
                            provider,
                            &profile,
                        )
                        .is_empty()
                    })
            }
        };
        capable.then_some(id)
    })
}

pub(crate) fn local_node() -> Value {
    let mut capabilities = serde_json::Map::new();
    publish(&mut capabilities);
    json!({"status":"online", "instance_id":super::node_registry::resolve_self_instance_id_without_config(),
        "capabilities":capabilities})
}

pub(crate) fn evaluate(
    node: &Value,
    provider: &str,
    auth_profile: &str,
    now: i64,
) -> ReadinessReport {
    let mut reasons = Vec::new();
    if node.get("status").and_then(Value::as_str) != Some("online") {
        reasons.push("node_offline".into());
    }
    match evidence(node, now) {
        Err(reason) => reasons.push(reason.into()),
        Ok(probe) => reasons.extend(provider_reasons(
            probe.providers.get(provider),
            auth_profile,
        )),
    }
    let poll = node
        .pointer("/capabilities/intake_poller")
        .and_then(|v| v.get(provider))
        .and_then(Value::as_i64);
    let ttl = if node["capabilities"][NOTIFIED_POLLER].as_bool() == Some(true) {
        NOTIFIED_POLLER_TTL_MS
    } else {
        POLLER_TTL_MS
    };
    if !poll.is_some_and(|at| at <= now.saturating_add(5_000) && now.saturating_sub(at) <= ttl) {
        reasons.push("intake_poller_stale".into());
    }
    ReadinessReport {
        eligible: reasons.is_empty(),
        reasons,
    }
}

pub(crate) fn awaiting_first_evidence(node: &Value, provider: &str, reasons: &[String]) -> bool {
    let capabilities = &node["capabilities"];
    node["status"] == "online"
        && !reasons.is_empty()
        && reasons.iter().all(|reason| match reason.as_str() {
            "execution_evidence_missing" => capabilities
                .get("execution_readiness")
                .is_some_and(Value::is_null),
            "intake_poller_stale" => capabilities["intake_poller"]
                .as_object()
                .is_some_and(|polls| !polls.contains_key(provider)),
            _ => false,
        })
}

pub(crate) fn expected_auth_profile(provider: &str, channel: &str, agent: &str) -> String {
    let bindings = crate::services::provider_auth_profile::queries::list_profile_bindings();
    bindings
        .iter()
        .find(|b| b.provider == provider && b.channel_id.as_deref() == Some(channel))
        .or_else(|| {
            bindings
                .iter()
                .find(|b| b.provider == provider && b.agent_id == agent && b.channel_id.is_none())
        })
        .map(|b| b.profile_id.clone())
        .or_else(|| {
            crate::services::provider_auth_profile::queries::provider_auth_primary_profiles()
                .get(provider)
                .cloned()
        })
        .unwrap_or_else(|| "default".into())
}

/// Rolling upgrades keep legacy nodes on their existing contract. A modern
/// node advertises the protocol even while its first probe is still pending.
pub(crate) fn evaluate_declared(node: &Value, provider: &str, profile: &str) -> ReadinessReport {
    if node
        .pointer("/capabilities/execution_readiness_version")
        .is_none()
    {
        return ReadinessReport {
            eligible: true,
            reasons: Vec::new(),
        };
    }
    with_forwarding(
        evaluate(
            node,
            provider,
            profile,
            chrono::Utc::now().timestamp_millis(),
        ),
        node,
    )
}

fn with_forwarding(mut report: ReadinessReport, node: &Value) -> ReadinessReport {
    if let Some(reason) = crate::services::session_forwarding::probe::readiness_reason(node) {
        report.reasons.push(reason);
        report.eligible = false;
    }
    report
}

pub fn attach_diagnostics(node: &mut Value) {
    let providers = node
        .pointer("/capabilities/intake_worker/providers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let reports: BTreeMap<_, _> = providers
        .iter()
        .filter_map(Value::as_str)
        .map(|p| {
            (
                p.to_owned(),
                with_forwarding(
                    evaluate(
                        node,
                        p,
                        &expected_auth_profile(p, "", ""),
                        chrono::Utc::now().timestamp_millis(),
                    ),
                    node,
                ),
            )
        })
        .collect();
    if let Ok(probe) = evidence(node, chrono::Utc::now().timestamp_millis()) {
        node["provider_readiness"] = json!(ProviderObservation::from_probe(&probe));
    }
    node["execution_readiness"] =
        json!({"providers":reports, "credential_evidence":"local_metadata"});
}

/// Called only after a successful claim query, including an empty queue. A
/// stuck/erroring poller cannot refresh this evidence via the node heartbeat.
pub(crate) fn record_poller_progress(provider: &str) -> bool {
    POLLERS.write().is_ok_and(|mut pollers| {
        pollers
            .insert(provider.to_owned(), chrono::Utc::now().timestamp_millis())
            .is_none()
    })
}

pub(crate) fn publish(capabilities: &mut serde_json::Map<String, Value>) {
    capabilities.insert("execution_readiness_version".into(), json!(1));
    capabilities.insert(NOTIFIED_POLLER.into(), json!(true));
    capabilities.insert(
        "execution_readiness".into(),
        SNAPSHOT
            .read()
            .ok()
            .and_then(|s| s.as_ref().and_then(|s| serde_json::to_value(s).ok()))
            .unwrap_or(Value::Null),
    );
    capabilities.insert(
        "intake_poller".into(),
        POLLERS
            .read()
            .ok()
            .and_then(|p| serde_json::to_value(&*p).ok())
            .unwrap_or(Value::Null),
    );
}

const COLLECTION_LIMIT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderObservation {
    pub observed_at_ms: i64,
    expires_at_ms: i64,
    providers: BTreeMap<String, ProviderCheck>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderCheck {
    cli_installed: bool,
    cli_usable: bool,
    version: Option<String>,
    credential_present: Option<bool>,
    failure: Option<ProviderFailure>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ProviderFailure {
    CliMissing,
    CliUnavailable,
    CliTimeout,
    CredentialsMissing,
}

fn version_number(raw: &str) -> Option<&str> {
    raw.lines().next()?.split_whitespace().find_map(|token| {
        let token = token.strip_prefix('v').unwrap_or(token);
        (token.len() <= 32
            && token.split('.').count() == 3
            && token
                .split('.')
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
        .then_some(token)
    })
}

fn has_credential_detector(spec: &provider_auth::ProviderAuthSpec) -> bool {
    !spec.credential_paths.is_empty() || !spec.env_keys.is_empty() || spec.auth_check_argv.is_some()
}

impl ProviderCheck {
    fn reason(&self, timeout: bool) -> Option<ProviderFailure> {
        if !self.cli_installed {
            Some(ProviderFailure::CliMissing)
        } else if !self.cli_usable {
            Some(if timeout {
                ProviderFailure::CliTimeout
            } else {
                ProviderFailure::CliUnavailable
            })
        } else if self.credential_present == Some(false) {
            Some(ProviderFailure::CredentialsMissing)
        } else {
            None
        }
    }
}

impl ProviderObservation {
    fn from_probe(probe: &ExecutionProbe) -> Self {
        let providers = crate::services::provider::provider_registry()
            .iter()
            .filter_map(|entry| {
                let evidence = probe.providers.get(entry.id)?;
                let mut check = ProviderCheck {
                    cli_installed: evidence.cli_installed,
                    cli_usable: evidence.cli_usable,
                    version: evidence
                        .version
                        .as_deref()
                        .and_then(version_number)
                        .map(str::to_owned),
                    credential_present: has_credential_detector(&entry.auth).then(|| {
                        let profile = expected_auth_profile(entry.id, "", "");
                        evidence.credential_profiles.get(&profile) == Some(&true)
                    }),
                    failure: None,
                };
                check.failure =
                    check.reason(evidence.failure.as_deref() == Some("version_probe_timeout"));
                Some((entry.id.to_owned(), check))
            })
            .collect();
        Self {
            observed_at_ms: probe.observed_at_ms,
            expires_at_ms: probe.expires_at_ms,
            providers,
        }
    }

    pub fn verify(&self, requested_at_ms: i64, previous: Option<i64>) -> Result<(), ProbeError> {
        let now = chrono::Utc::now().timestamp_millis();
        if self.observed_at_ms
            < requested_at_ms.saturating_sub(COLLECTION_LIMIT.as_millis() as i64 + 5_000)
            || self.observed_at_ms > now.saturating_add(5_000)
            || self.expires_at_ms <= now
            || self.observed_at_ms.checked_add(PROBE_TTL_MS) != Some(self.expires_at_ms)
            || previous.is_some_and(|at| self.observed_at_ms <= at)
        {
            return Err(ProbeError::EvidenceStale);
        }
        if self.providers.is_empty()
            || self.providers.iter().any(|(id, check)| {
                !crate::services::provider::provider_registry()
                    .iter()
                    .any(|entry| {
                        entry.id == id.as_str()
                            && has_credential_detector(&entry.auth)
                                == check.credential_present.is_some()
                    })
                    || (check.cli_usable && !check.cli_installed)
                    || (!check.cli_usable && check.version.is_some())
                    || check
                        .version
                        .as_deref()
                        .is_some_and(|v| version_number(v) != Some(v))
                    || check.failure
                        != check.reason(check.failure == Some(ProviderFailure::CliTimeout))
            })
        {
            return Err(ProbeError::InvalidResponse);
        }
        Ok(())
    }
}

mod sharing {
    use std::sync::{Arc, Mutex, Weak};
    use tokio::sync::watch;

    pub struct Flight<T>(Mutex<Weak<watch::Sender<Option<T>>>>);

    impl<T: Send + Sync + 'static> Default for Flight<T> {
        fn default() -> Self {
            Self::new()
        }
    }

    impl<T: Send + Sync + 'static> Flight<T> {
        pub const fn new() -> Self {
            Self(Mutex::new(Weak::new()))
        }

        pub fn subscribe(
            &self,
            run: impl FnOnce() -> T + Send + 'static,
        ) -> watch::Receiver<Option<T>> {
            let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sender) = slot.upgrade()
                && sender.borrow().is_none()
            {
                return sender.subscribe();
            }
            let (sender, receiver) = watch::channel(None);
            let sender = Arc::new(sender);
            *slot = Arc::downgrade(&sender);
            tokio::task::spawn_blocking(move || {
                let _ = sender.send_replace(Some(run()));
            });
            receiver
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use sharing::Flight as ProbeFlightForTests;

pub async fn refresh(config: Arc<Config>) -> Result<ProviderObservation, ProbeError> {
    static FLIGHT: sharing::Flight<Result<ProviderObservation, ProbeError>> =
        sharing::Flight::new();
    let start = std::time::Instant::now();
    let mut rx = FLIGHT.subscribe(move || {
        if start.elapsed() >= COLLECTION_LIMIT {
            return Err(ProbeError::Timeout);
        }
        let snapshot = collect(&config, start)?;
        let observation = ProviderObservation::from_probe(&snapshot);
        let mut cached = SNAPSHOT.write().map_err(|_| ProbeError::Unavailable)?;
        if start.elapsed() >= COLLECTION_LIMIT {
            return Err(ProbeError::Timeout);
        }
        if cached
            .as_ref()
            .is_some_and(|old| old.observed_at_ms >= snapshot.observed_at_ms)
        {
            return Err(ProbeError::EvidenceStale);
        }
        *cached = Some(snapshot);
        Ok(observation)
    });
    let result = tokio::time::timeout(COLLECTION_LIMIT, rx.wait_for(Option::is_some))
        .await
        .map_err(|_| ProbeError::Timeout)?
        .map_err(|_| ProbeError::Unavailable)?
        .as_ref()
        .cloned();
    result.ok_or(ProbeError::Unavailable)?
}

pub(crate) fn spawn_probe(config: Config, pool: sqlx::PgPool, instance_id: String) {
    let config = Arc::new(config);
    tokio::spawn(async move {
        let mut published = false;
        loop {
            match refresh(config.clone()).await {
                Ok(_) if !published => {
                    published = super::node_registry::refresh_worker_node_runtime_capabilities(
                        &pool,
                        &instance_id,
                    )
                    .await
                    .inspect_err(
                        |error| tracing::warn!(%error, "execution evidence publish failed"),
                    )
                    .is_ok();
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(?error, "cluster execution probe failed"),
            }
            tokio::time::sleep(PROBE_INTERVAL).await;
        }
    });
}

fn collect(config: &Config, start: std::time::Instant) -> Result<ExecutionProbe, ProbeError> {
    let observed_at_ms = chrono::Utc::now().timestamp_millis();
    let catalog = provider_auth_profile::queries::provider_auth_catalog();
    let mut providers = BTreeMap::new();
    for entry in crate::services::provider::provider_registry() {
        if start.elapsed() >= COLLECTION_LIMIT {
            return Err(ProbeError::Timeout);
        }
        if let Some(kind) = entry.kind() {
            providers.insert(
                entry.id.to_owned(),
                collect_fresh_provider(&kind, &catalog)?,
            );
        }
    }
    if start.elapsed() >= COLLECTION_LIMIT {
        return Err(ProbeError::Timeout);
    }
    let mut tool_names = vec!["git", "tmux"];
    if let Some(configured) = config
        .cluster
        .capabilities
        .get("tools")
        .and_then(Value::as_array)
    {
        tool_names.extend(configured.iter().filter_map(Value::as_str).take(32));
    }
    let tools: BTreeMap<_, _> = tool_names
        .into_iter()
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
        .map(|name| {
            (
                name.to_owned(),
                platform::binary_resolver::resolve_binary_with_login_shell(name).is_some(),
            )
        })
        .collect();
    let repositories = config
        .github
        .repo_dirs
        .keys()
        .take(64)
        .map(|id| {
            let ready = crate::services::git::resolve_repo_dir_for_id(Some(id))
                .ok()
                .flatten()
                .is_some_and(|path| {
                    std::path::Path::new(&path).is_dir()
                        && crate::services::git::repo_resolver::repo_id_for_dir(&path).as_deref()
                            == Some(id)
                });
            (id.clone(), ready)
        })
        .collect();
    let mut backends = vec!["process".into()];
    if cfg!(unix) && platform::tmux::is_available() {
        backends.push("tmux".into());
    }
    let root = crate::config::runtime_root().unwrap_or_else(|| config.data.dir.clone());
    Ok(ExecutionProbe {
        schema: 1,
        boot_id: boot_id(),
        observed_at_ms,
        expires_at_ms: observed_at_ms.saturating_add(PROBE_TTL_MS),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        runtime_profile: config.cluster.runtime_profile,
        release: crate::services::release_source::health_json(false),
        providers,
        tools,
        repositories,
        backends,
        disk_free_bytes: crate::services::disk_monitor::probe(&root).map(|p| p.free_bytes),
    })
}

fn capture_keychain(mut command: std::process::Command) -> Result<Option<Vec<u8>>, ()> {
    use crate::services::process::{
        GroupStop, capture_group_output, configure_child_process_group,
    };
    use std::process::Stdio;

    configure_child_process_group(&mut command);
    let Ok(child) = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Ok(None);
    };
    match capture_group_output(child, Duration::from_secs(2), 64 * 1024, || false) {
        Ok(output) if output.stop == GroupStop::Exited && !output.capture_incomplete => {
            Ok(output.status.success().then_some(output.stdout.bytes))
        }
        _ => Err(()),
    }
}

fn collect_fresh_provider(
    kind: &ProviderKind,
    catalog: &HashMap<String, ProviderAuthProfileDef>,
) -> Result<ProviderEvidence, ProbeError> {
    let id = kind.as_str();
    let entry = kind.registry_entry().ok_or(ProbeError::Unavailable)?;
    let resolution = if *kind == ProviderKind::Claude {
        crate::services::claude_command::ClaudeBinary::resolve()
            .ok()
            .map(|(_, resolution)| resolution)
    } else {
        Some(platform::resolve_provider_binary(
            entry.capabilities.binary_name,
        ))
    };
    let resolved = resolution
        .as_ref()
        .and_then(|r| r.resolved_path.as_deref().map(|path| (path, r)));
    let (version, failure) = resolved
        .map(|(path, r)| platform::binary_resolver::probe_resolved_binary_version(path, r))
        .unwrap_or_default();
    let login_fixture = *kind == ProviderKind::Claude
        && crate::config::test_instance::environment::claude_login_enabled();
    let default_present = if login_fixture {
        crate::config::test_instance::environment::claude_login_presence().unwrap_or(false)
    } else {
        provider_auth::readiness_credential_present(id, &entry.auth, capture_keychain)
            .map_err(|_| ProbeError::Timeout)?
    };
    Ok(ProviderEvidence {
        cli_installed: resolved.is_some(),
        cli_usable: version.is_some() && failure.is_none(),
        version: version
            .as_deref()
            .and_then(version_number)
            .map(str::to_owned),
        failure,
        credential_profiles: credential_profiles(kind, catalog, default_present),
        authentication_verified: false,
        quota_verified: false,
    })
}

fn credential_profiles(
    kind: &ProviderKind,
    catalog: &HashMap<String, ProviderAuthProfileDef>,
    default_present: bool,
) -> BTreeMap<String, bool> {
    let id = kind.as_str();
    let mut profiles = BTreeMap::from([("default".into(), default_present)]);
    let Some(entry) = kind.registry_entry() else {
        return profiles;
    };
    for (profile_id, profile) in catalog {
        if profile.provider != id {
            continue;
        }
        let present = if id == "claude"
            && profile_id == "test-claude"
            && crate::config::test_instance::environment::claude_login_enabled()
        {
            default_present
        } else {
            provider_auth_profile::resolve(kind.clone(), Some(profile_id), None, catalog)
                .ok()
                .is_some_and(|overlay| {
                    if overlay.is_default() {
                        default_present
                    } else {
                        provider_auth::detect_provider_credentials_with_overlay(
                            id,
                            &entry.auth,
                            Some(&overlay),
                        )
                        .credential_present
                    }
                })
        };
        profiles.insert(profile_id.clone(), present);
    }
    profiles
}

fn collect_provider(
    kind: &ProviderKind,
    catalog: &HashMap<String, ProviderAuthProfileDef>,
) -> Option<ProviderEvidence> {
    let probe = readiness_probe(kind)?;
    Some(ProviderEvidence {
        cli_installed: probe.resolution.resolved_path.is_some(),
        cli_usable: probe.version.is_some() && probe.probe_failure_kind.is_none(),
        version: probe.version.map(|v| v.chars().take(256).collect()),
        failure: probe.probe_failure_kind,
        credential_profiles: credential_profiles(kind, catalog, probe.credential_present),
        authentication_verified: false,
        quota_verified: false,
    })
}

fn readiness_probe(kind: &ProviderKind) -> Option<crate::services::provider::ProviderRuntimeProbe> {
    if *kind != ProviderKind::Claude
        || !crate::config::test_instance::environment::claude_login_enabled()
    {
        return kind.probe_runtime();
    }
    let entry = kind.registry_entry()?;
    let binary = platform::probe_provider_binary_version(entry.capabilities.binary_name);
    Some(crate::services::provider::ProviderRuntimeProbe {
        provider: kind.clone(),
        capabilities: entry.capabilities,
        resolution: binary.resolution,
        version: binary.version_output,
        probe_failure_kind: binary.probe_failure_kind,
        skipped_candidate_failures: binary.skipped_candidate_failures,
        credential_present: crate::config::test_instance::environment::claude_login_presence()
            .unwrap_or(false),
        credential_source: None,
    })
}

#[cfg(any(test, feature = "test-support"))]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub use tests::ScopedExecutionProbe;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn collect_for_login_test() -> ExecutionProbe {
    collect(&Config::default(), std::time::Instant::now()).unwrap()
}

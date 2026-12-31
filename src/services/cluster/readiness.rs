use crate::services::provider::runtime::ProviderRuntimeExt;
use crate::services::session_forwarding::probe::ProbeError;
use std::collections::{BTreeMap, HashMap};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::Config;
use crate::db::intake_outbox::IntakeOutboxRow;
use crate::domain::provider::ProviderKind;
use crate::domain::provider_auth_profile::ProviderAuthProfileDef;
use crate::services::{platform, provider_auth, provider_auth_profile};

const PROBE_TTL_MS: i64 = 120_000;
const POLLER_TTL_MS: i64 = 30_000;
const NOTIFIED_POLLER_TTL_MS: i64 = 60_000 + POLLER_TTL_MS;
const NOTIFIED_POLLER: &str = "intake_poller_pg_wakeup";
pub(super) const PROBE_INTERVAL: Duration = Duration::from_millis(PROBE_TTL_MS as u64 / 4);

#[derive(Default)]
struct LocalEvidence {
    probe: Option<ExecutionProbe>,
    pollers: BTreeMap<String, i64>,
}

static SNAPSHOT: LazyLock<RwLock<LocalEvidence>> = LazyLock::new(Default::default);

pub fn boot_id() -> String {
    crate::services::process_boot::initialize().id.clone()
}

mod execution_probe {
    use super::*;

    #[derive(Clone, Debug, Default, Serialize, Deserialize)]
    pub struct ProviderEvidence {
        #[serde(default)]
        pub cli_installed: bool,
        pub cli_usable: bool,
        pub version: Option<String>,
        pub failure: Option<String>,
        pub credential_profiles: BTreeMap<String, bool>,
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
        pub providers: BTreeMap<String, ProviderEvidence>,
        pub tools: BTreeMap<String, bool>,
        pub repositories: BTreeMap<String, bool>,
        pub backends: Vec<String>,
        pub disk_free_bytes: Option<u64>,
    }
}

pub(crate) use execution_probe::{ExecutionProbe, ProviderEvidence};

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct ReadinessReport {
    pub eligible: bool,
    pub reasons: Vec<String>,
}

impl From<Vec<String>> for ReadinessReport {
    fn from(reasons: Vec<String>) -> Self {
        Self {
            eligible: reasons.is_empty(),
            reasons,
        }
    }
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

fn provider_reasons(
    evidence: Option<&ProviderEvidence>,
    provider: &str,
    profile: Option<&str>,
) -> Vec<String> {
    let Some(evidence) = evidence else {
        return vec!["provider_not_probed".into()];
    };
    if evidence.failure.as_deref() == Some("provider_probe_timeout") {
        return vec!["provider_probe_timeout".into()];
    }
    let mut reasons = Vec::new();
    if !evidence.cli_usable {
        reasons.push("provider_cli_unavailable".into());
    }
    let credentials_detectable = crate::services::provider::registry::provider_registry()
        .iter()
        .find(|entry| entry.id == provider)
        .is_none_or(|entry| entry.auth.has_credential_detector());
    if credentials_detectable
        && profile.is_some_and(|id| evidence.credential_profiles.get(id) != Some(&true))
    {
        reasons.push(
            if evidence.failure.as_deref() == Some("credential_probe_timeout") {
                "provider_credential_probe_timeout"
            } else {
                "provider_credentials_missing"
            }
            .into(),
        );
    }
    reasons
}

pub async fn gateway_execution_reasons(provider: &ProviderKind) -> Vec<String> {
    let profile = expected_auth_profile(provider.as_str(), "", "");
    gateway_execution_reasons_for_profile(provider, &profile).await
}

pub async fn gateway_execution_reasons_for_profile(
    provider: &ProviderKind,
    profile: &str,
) -> Vec<String> {
    let now = chrono::Utc::now().timestamp_millis();
    if let Some(reasons) = SNAPSHOT.read().ok().and_then(|snapshot| {
        snapshot
            .probe
            .as_ref()
            .filter(|p| probe_is_fresh(p, now))
            .map(|p| {
                provider_reasons(
                    p.providers.get(provider.as_str()),
                    provider.as_str(),
                    Some(profile),
                )
            })
    }) {
        return reasons;
    }

    let kind = provider.clone();
    let task = tokio::task::spawn_blocking(move || {
        let catalog = provider_auth_profile::queries::provider_auth_catalog();
        collect_fresh_provider(&kind, &catalog)
    });
    let result = match tokio::time::timeout(PROVIDER_PROBE_TIMEOUT, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(ProbeError::Unavailable),
        Err(_) => Err(ProbeError::Timeout),
    };
    gateway_probe_reasons(result, provider, profile)
}

fn gateway_probe_reasons(
    result: Result<ProviderEvidence, ProbeError>,
    provider: &ProviderKind,
    profile: &str,
) -> Vec<String> {
    match result {
        Ok(evidence) => provider_reasons(Some(&evidence), provider.as_str(), Some(profile)),
        Err(ProbeError::Timeout) => vec!["provider_probe_timeout".into()],
        Err(_) => vec!["execution_evidence_unavailable".into()],
    }
}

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
        let holds_token = |capabilities: &Value| {
            capabilities["discord_gateway_candidates"][provider.as_str()]
                .as_array()
                .map(|tokens| tokens.iter().any(|token| token == token_hash))
        };
        let ready = |capabilities: &Value| {
            let probe = published_probe(capabilities, now).ok()?;
            let evidence = probe.providers.get(provider.as_str());
            Some(provider_reasons(evidence, provider.as_str(), Some(&profile)).is_empty())
        };
        let capabilities = &node["capabilities"];
        let current = holds_token(capabilities);
        let capable = current != Some(false)
            && current
                .and_then(|_| ready(capabilities))
                .unwrap_or_else(|| {
                    let previous = &capabilities["discord_gateway_restart"];
                    holds_token(previous) == Some(true) && ready(previous) == Some(true)
                });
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
    auth_profile: Option<&str>,
    now: i64,
) -> ReadinessReport {
    let mut reasons: Vec<String> = Vec::new();
    if node.get("status").and_then(Value::as_str) != Some("online") {
        reasons.push("node_offline".into());
    }
    match evidence(node, now) {
        Err(reason) => reasons.push(reason.into()),
        Ok(probe) => reasons.extend(provider_reasons(
            probe.providers.get(provider),
            provider,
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
    reasons.into()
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

pub(crate) fn placement_auth_profile(
    provider: &str,
    channel: &str,
    agent: &str,
) -> Result<String, crate::services::provider_auth_profile::AuthProfileError> {
    crate::services::org_schema::configured_launch_profile(
        crate::services::org_catalog::load_runtime_auth_catalog().as_ref(),
        &crate::domain::provider::ProviderKind::from_str_or_unsupported(provider),
        channel.parse().ok(),
        (!agent.is_empty()).then_some(agent),
    )
    .map(|profile| profile.unwrap_or_else(|| "default".into()))
}

pub(crate) fn expected_auth_profile(provider: &str, channel: &str, agent: &str) -> String {
    match placement_auth_profile(provider, channel, agent) {
        Ok(id) => id,
        Err(crate::services::provider_auth_profile::AuthProfileError::ProviderMismatch {
            profile_id,
            ..
        }) => profile_id,
        _ => "default".into(),
    }
}

pub(crate) fn input_auth_profile(row: &IntakeOutboxRow) -> String {
    expected_auth_profile(&row.provider, &row.channel_id, &row.agent_id)
}

pub(crate) fn evaluate_declared(
    node: &Value,
    provider: &str,
    profile: Option<&str>,
) -> ReadinessReport {
    placement_readiness(node, provider, profile, false)
}
pub(crate) fn placement_readiness(
    node: &Value,
    provider: &str,
    profile: Option<&str>,
    required: bool,
) -> ReadinessReport {
    let legacy = node
        .pointer("/capabilities/execution_readiness_version")
        .is_none();
    if legacy && !required {
        return Vec::<String>::new().into();
    }
    let now = chrono::Utc::now().timestamp_millis();
    let report = evaluate(node, provider, profile, now);
    if legacy {
        report
    } else {
        with_forwarding(report, node)
    }
}

fn with_forwarding(mut report: ReadinessReport, node: &Value) -> ReadinessReport {
    let forwarding = crate::services::session_forwarding::probe::readiness_reason(node);
    report.reasons.extend(forwarding);
    report.reasons.into()
}

pub fn attach_diagnostics(node: &mut Value, direct_worker_ready: fn(&Value, &str) -> Option<bool>) {
    let now = chrono::Utc::now().timestamp_millis();
    let reports: BTreeMap<_, _> = node
        .pointer("/capabilities/intake_worker/providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|p| {
            let report = evaluate(node, p, Some(&expected_auth_profile(p, "", "")), now);
            let report = match direct_worker_ready(node, p) {
                None => with_forwarding(report, node),
                Some(true) => report,
                Some(false) => {
                    let mut reasons = report.reasons;
                    reasons.push("direct_worker_unavailable".into());
                    reasons.into()
                }
            };
            (p.to_owned(), report)
        })
        .collect();
    if let Ok(probe) = evidence(node, now) {
        node["provider_readiness"] = json!(ProviderObservation::from_probe(&probe));
    }
    node["execution_readiness"] =
        json!({"providers":reports, "credential_evidence":"local_metadata"});
}

pub(crate) fn record_poller_progress(provider: &str) -> bool {
    SNAPSHOT.write().is_ok_and(|mut state| {
        state
            .pollers
            .insert(provider.to_owned(), chrono::Utc::now().timestamp_millis())
            .is_none()
    })
}

pub(crate) fn publish(capabilities: &mut serde_json::Map<String, Value>) {
    let state = SNAPSHOT.read().ok();
    capabilities.extend([
        ("execution_readiness_version".into(), json!(1)),
        (NOTIFIED_POLLER.into(), json!(true)),
        (
            "execution_readiness".into(),
            json!(state.as_ref().and_then(|s| s.probe.as_ref())),
        ),
        (
            "intake_poller".into(),
            json!(state.as_ref().map(|s| &s.pollers)),
        ),
    ]);
}

const KEYCHAIN_CAPTURE_TIMEOUT: Duration = Duration::from_secs(4);
const AUX_PROBE_TIMEOUT: Duration = Duration::from_secs(6);
const PROVIDER_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const COLLECTION_LIMIT: Duration = Duration::from_secs(10);

const _: () = {
    assert!(
        platform::binary_resolver::VERSION_PROBE_TIMEOUT.as_millis()
            < AUX_PROBE_TIMEOUT.as_millis()
    );
    assert!(KEYCHAIN_CAPTURE_TIMEOUT.as_millis() < AUX_PROBE_TIMEOUT.as_millis());
    assert!(AUX_PROBE_TIMEOUT.as_millis() < PROVIDER_PROBE_TIMEOUT.as_millis());
    assert!(PROVIDER_PROBE_TIMEOUT.as_millis() < COLLECTION_LIMIT.as_millis());
    assert!(COLLECTION_LIMIT.as_millis() < 11_000);
    assert!(13_000 < PROBE_INTERVAL.as_millis());
    assert!(PROBE_INTERVAL.as_millis() * 4 <= PROBE_TTL_MS as u128);
};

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

impl ProviderCheck {
    fn reason(&self, timeout: bool) -> Option<ProviderFailure> {
        match (self.cli_installed, self.cli_usable) {
            (false, _) => Some(ProviderFailure::CliMissing),
            (_, false) if timeout => Some(ProviderFailure::CliTimeout),
            (_, false) => Some(ProviderFailure::CliUnavailable),
            _ => (self.credential_present == Some(false))
                .then_some(ProviderFailure::CredentialsMissing),
        }
    }
}

impl ProviderObservation {
    fn from_probe(probe: &ExecutionProbe) -> Self {
        let providers = crate::services::provider::registry::provider_registry()
            .iter()
            .filter_map(|entry| {
                let evidence = probe.providers.get(entry.id)?;
                if evidence.failure.as_deref() == Some("provider_probe_timeout") {
                    return None;
                }
                let mut check = ProviderCheck {
                    cli_installed: evidence.cli_installed,
                    cli_usable: evidence.cli_usable,
                    version: evidence
                        .version
                        .as_deref()
                        .and_then(version_number)
                        .map(str::to_owned),
                    credential_present: entry.auth.has_credential_detector().then(|| {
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
                !crate::services::provider::registry::provider_registry()
                    .iter()
                    .any(|entry| {
                        entry.id == id.as_str()
                            && entry.auth.has_credential_detector()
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
            .probe
            .as_ref()
            .is_some_and(|old| old.observed_at_ms >= snapshot.observed_at_ms)
        {
            return Err(ProbeError::EvidenceStale);
        }
        cached.probe = Some(snapshot);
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

fn collect(config: &Config, start: std::time::Instant) -> Result<ExecutionProbe, ProbeError> {
    let catalog = provider_auth_profile::queries::provider_auth_catalog();
    collect_with(
        config,
        start,
        ProbeBudgets {
            collection: COLLECTION_LIMIT,
            provider: PROVIDER_PROBE_TIMEOUT,
            auxiliary: AUX_PROBE_TIMEOUT,
        },
        move |kind| collect_fresh_provider(kind, &catalog),
    )
}

#[derive(Clone, Copy)]
struct ProbeBudgets {
    collection: Duration,
    provider: Duration,
    auxiliary: Duration,
}

fn collect_with(
    config: &Config,
    start: std::time::Instant,
    budgets: ProbeBudgets,
    probe: impl Fn(&ProviderKind) -> Result<ProviderEvidence, ProbeError> + Send + Sync + 'static,
) -> Result<ExecutionProbe, ProbeError> {
    let observed_at_ms = chrono::Utc::now().timestamp_millis();
    let limit = start + budgets.collection;
    let deadline = limit.min(start + budgets.provider);
    let probe = Arc::new(probe);
    let mut providers = BTreeMap::new();
    let (tx, rx) = mpsc::channel();
    for entry in crate::services::provider::registry::provider_registry() {
        let Some(kind) = entry.kind() else { continue };
        providers.insert(
            entry.id.to_owned(),
            ProviderEvidence {
                failure: Some("provider_probe_timeout".into()),
                ..Default::default()
            },
        );
        let tx = tx.clone();
        let probe = probe.clone();
        thread::spawn(move || {
            if let Ok(evidence) = probe(&kind)
                && Instant::now() < deadline
            {
                let _ = tx.send((entry.id, evidence));
            }
        });
    }
    drop(tx);
    let auxiliary = limit.min(start + budgets.auxiliary);
    let (tx, aux) = mpsc::channel();
    collect_tools(config, tx.clone());
    collect_repositories(config, auxiliary, tx);
    let mut tools = BTreeMap::new();
    let mut repositories = BTreeMap::new();
    while let Ok(item) = aux.recv_timeout(auxiliary.saturating_duration_since(Instant::now())) {
        if Instant::now() >= auxiliary {
            break;
        }
        match item {
            Auxiliary::Tool(name, present) => {
                tools.insert(name, present);
            }
            Auxiliary::Repository(id, ready) => {
                repositories.insert(id, ready);
            }
        }
    }
    drop(aux);
    let mut completed = false;
    while let Ok((id, evidence)) =
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        completed = true;
        providers.insert(id.to_owned(), evidence);
    }
    if !completed || Instant::now() >= limit {
        return Err(ProbeError::Timeout);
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
        backends: vec!["process".into()],
        disk_free_bytes: crate::services::disk_monitor::probe(&root).map(|p| p.free_bytes),
    })
}

enum Auxiliary {
    Tool(String, bool),
    Repository(String, bool),
}

fn collect_tools(config: &Config, tx: mpsc::Sender<Auxiliary>) {
    let configured = config.cluster.capabilities.get("tools").cloned();
    thread::spawn(move || {
        let mut tool_names = vec!["git"];
        tool_names.extend(crate::domain::host_observation::hosted_kinds().map(|kind| kind.label()));
        if let Some(configured) = configured.as_ref().and_then(Value::as_array) {
            tool_names.extend(configured.iter().filter_map(Value::as_str).take(32));
        }
        let names: Vec<_> = tool_names
            .into_iter()
            .filter(|name| {
                !name.is_empty()
                    && name.len() <= 64
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            })
            .collect();
        for (name, path) in platform::binary_resolver::resolve_binaries_with_shared_path(&names) {
            if tx
                .send(Auxiliary::Tool(name.to_owned(), path.is_some()))
                .is_err()
            {
                break;
            }
        }
    });
}

fn collect_repositories(config: &Config, deadline: Instant, tx: mpsc::Sender<Auxiliary>) {
    let ids: Vec<_> = config.github.repo_dirs.keys().take(64).cloned().collect();
    let workers = ids.len().min(4);
    let queue = Arc::new(std::sync::Mutex::new(ids.into_iter()));
    for _ in 0..workers {
        let tx = tx.clone();
        let queue = queue.clone();
        thread::spawn(move || {
            while Instant::now() < deadline {
                let Some(id) = queue.lock().ok().and_then(|mut ids| ids.next()) else {
                    break;
                };
                let ready = crate::services::git::repo_resolver::verified_repo_dir(&id);
                if tx.send(Auxiliary::Repository(id, ready)).is_err() {
                    break;
                }
            }
        });
    }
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
    match capture_group_output(child, KEYCHAIN_CAPTURE_TIMEOUT, 64 * 1024, || false) {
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
    let entry = kind.registry_entry().ok_or(ProbeError::Unavailable)?;
    let login_fixture = *kind == ProviderKind::Claude
        && crate::config::test_instance::environment::claude_login_enabled();
    let credential = thread::spawn(move || {
        if login_fixture {
            Ok(crate::config::test_instance::environment::claude_login_presence().unwrap_or(false))
        } else {
            provider_auth::readiness_credential_present(entry.id, &entry.auth, capture_keychain)
        }
    });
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
    let default_present = credential.join().map_err(|_| ProbeError::Unavailable)?;
    Ok(provider_evidence(
        resolved.is_some(),
        version,
        failure,
        default_present,
        |present| credential_profiles(kind, catalog, present),
    ))
}

fn provider_evidence(
    cli_installed: bool,
    version: Option<String>,
    failure: Option<String>,
    default_present: Result<bool, ()>,
    profiles: impl FnOnce(bool) -> BTreeMap<String, bool>,
) -> ProviderEvidence {
    ProviderEvidence {
        cli_installed,
        cli_usable: version.is_some() && failure.is_none(),
        version: version
            .as_deref()
            .and_then(version_number)
            .map(str::to_owned),
        failure: if default_present.is_err() {
            Some("credential_probe_timeout".into())
        } else {
            failure
        },
        credential_profiles: profiles(default_present.unwrap_or(false)),
        authentication_verified: false,
        quota_verified: false,
    }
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

#[cfg(any(test, feature = "test-support"))]
mod tests;

#[cfg(any(test, feature = "test-support"))]
pub use tests::ScopedExecutionProbe;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn collect_for_login_test() -> ExecutionProbe {
    collect(&Config::default(), std::time::Instant::now()).unwrap()
}

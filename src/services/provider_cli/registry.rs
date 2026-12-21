use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A named channel snapshot for a single provider binary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCliChannel {
    /// Resolved binary path at registration time.
    pub path: String,
    /// Canonical (symlink-resolved) binary path.
    pub canonical_path: String,
    /// Version string returned by `<binary> --version`.
    pub version: String,
    /// Full version output (may differ from trimmed `version`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_output: Option<String>,
    /// Resolution source: env_override / current_path / login_shell_path / fallback_path.
    pub source: String,
    pub checked_at: DateTime<Utc>,
    /// Freeform evidence bag (e.g. smoke status, binary hash).
    #[serde(default)]
    pub evidence: HashMap<String, String>,
}

/// Per-provider channel map. Keys are "current", "candidate", "default", "previous".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderChannels {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<ProviderCliChannel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate: Option<ProviderCliChannel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<ProviderCliChannel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<ProviderCliChannel>,
    /// Per-agent channel override. Key is agent_id; value is channel name.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub agent_overrides: HashMap<String, String>,
}

/// Root registry file. Stored at `~/.adk/{env}/config/provider-cli-registry.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCliRegistry {
    pub schema_version: u32,
    /// Key is provider id: "codex", "claude".
    #[serde(default)]
    pub providers: HashMap<String, ProviderChannels>,
    pub updated_at: DateTime<Utc>,
}

impl Default for ProviderCliRegistry {
    fn default() -> Self {
        Self {
            schema_version: 1,
            providers: HashMap::new(),
            updated_at: Utc::now(),
        }
    }
}

impl ProviderCliRegistry {
    /// Returns the channel override for a specific agent within a provider, if any.
    pub fn agent_channel(&self, provider: &str, agent_id: &str) -> Option<&str> {
        self.providers
            .get(provider)?
            .agent_overrides
            .get(agent_id)
            .map(|s| s.as_str())
    }
}

/// Migration state for one provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MigrationState {
    Planned,
    CurrentSnapshotted,
    SmokeCurrentPassed,
    PreviousPreserved,
    UpgradePlanned,
    UpgradeSucceeded,
    CandidateDiscovered,
    SmokeCandidatePassed,
    CanarySelected,
    CanarySessionSafeEnding,
    CanarySessionRecreated,
    CanaryActive,
    CanaryPassed,
    AwaitingOperatorPromote,
    ProviderSessionsSafeEnding,
    ProviderSessionsRecreated,
    ProviderAgentsMigrated,
    RolledBack,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationHistoryEntry {
    pub from_state: MigrationState,
    pub to_state: MigrationState,
    pub transitioned_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// Persisted migration state file. Stored at
/// `~/.adk/{env}/state/provider-cli-migration.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCliMigrationState {
    pub schema_version: u32,
    pub provider: String,
    pub state: MigrationState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_channel: Option<ProviderCliChannel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_channel: Option<ProviderCliChannel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollback_target: Option<String>,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub history: Vec<MigrationHistoryEntry>,
}

/// Smoke test result for a single provider binary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmokeCheckStatus {
    Ok,
    Failed,
    Skipped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmokeChecks {
    pub version: SmokeCheckStatus,
    pub auth: SmokeCheckStatus,
    pub simple: SmokeCheckStatus,
    pub structured: SmokeCheckStatus,
    pub stream: SmokeCheckStatus,
    pub resume: SmokeCheckStatus,
    pub cancel: SmokeCheckStatus,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmokeResult {
    pub provider: String,
    pub channel: String,
    pub candidate_path: String,
    pub canonical_path: String,
    pub checks: SmokeChecks,
    /// "ok" | "failed" | "partial"
    pub overall_status: String,
    #[serde(default)]
    pub evidence: HashMap<String, String>,
    pub checked_at: DateTime<Utc>,
}

/// Per-session launch artifact. Stored at
/// `~/.adk/{env}/runtime/provider-cli-launch/<session_key>.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchArtifact {
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    /// Registry channel used at launch: "current", "candidate", "default".
    pub channel: String,
    pub cli_path: String,
    pub canonical_path: String,
    pub cli_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmux_session: Option<String>,
    pub launched_at: DateTime<Utc>,
}

/// Allowlisted update strategy for a single provider.
/// Defined as compile-time constants only — not deserialized from files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ProviderCliUpdateStrategy {
    pub provider: &'static str,
    pub install_source: &'static str,
    /// Full argv for the update command. No shell expansion.
    pub command_argv: &'static [&'static str],
    pub expected_binary_name: &'static str,
    /// True when upgrade overwrites the binary at the same canonical path.
    /// Requires previous binary to be preserved BEFORE running the upgrade.
    pub mutates_in_place: bool,
    /// True when the package manager is expected to move the canonical binary
    /// path during upgrade while the previous binary still needs preservation.
    pub allow_candidate_path_change: bool,
}

pub const PROVIDER_UPDATE_STRATEGIES: &[ProviderCliUpdateStrategy] = &[
    ProviderCliUpdateStrategy {
        provider: "codex",
        install_source: "npm-global",
        command_argv: &["npm", "install", "-g", "@openai/codex"],
        expected_binary_name: "codex",
        mutates_in_place: true,
        allow_candidate_path_change: false,
    },
    ProviderCliUpdateStrategy {
        provider: "claude",
        install_source: "npm-global",
        command_argv: &["npm", "install", "-g", "@anthropic-ai/claude-code"],
        expected_binary_name: "claude",
        mutates_in_place: true,
        allow_candidate_path_change: false,
    },
];

pub fn update_strategy_for(provider: &str) -> Option<&'static ProviderCliUpdateStrategy> {
    PROVIDER_UPDATE_STRATEGIES
        .iter()
        .find(|s| s.provider == provider)
}

/// `~/.adk/{env}/config/provider-cli-registry.json`
fn registry_path(root: &Path) -> PathBuf {
    root.join("config").join("provider-cli-registry.json")
}

/// `~/.adk/{env}/state/provider-cli-migration-{provider}.json`
fn migration_state_path(root: &Path, provider: &str) -> PathBuf {
    root.join("state").join(format!(
        "provider-cli-migration-{}.json",
        sanitize_file_component(provider)
    ))
}

/// `~/.adk/{env}/runtime/provider-cli-launch/{session_key}.json`
pub fn launch_artifacts_dir(root: &Path) -> PathBuf {
    root.join("runtime").join("provider-cli-launch")
}

/// `~/.adk/{env}/runtime/provider-cli-launch/{session_key}.json`
fn launch_artifact_path(root: &Path, session_key: &str) -> PathBuf {
    launch_artifacts_dir(root).join(format!("{}.json", session_key_file_stem(session_key)))
}

/// `~/.adk/{env}/runtime/provider-cli-smoke/{provider}-{channel}.json`
fn smoke_result_path(root: &Path, provider: &str, channel: &str) -> PathBuf {
    root.join("runtime")
        .join("provider-cli-smoke")
        .join(format!(
            "{}-{}.json",
            sanitize_file_component(provider),
            sanitize_file_component(channel)
        ))
}

pub fn preserved_previous_tree_path(entry_path: &Path) -> PathBuf {
    let mut name = entry_path
        .file_name()
        .map(OsString::from)
        .unwrap_or_else(|| OsString::from("previous-binary"));
    name.push(".tree");

    entry_path
        .parent()
        .map(|parent| parent.join(&name))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn sanitize_file_component(raw: &str) -> String {
    let component: String = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let component = component.trim_matches(|ch| matches!(ch, '.' | '_'));
    if component.is_empty() {
        "default".to_string()
    } else {
        component.to_string()
    }
}

fn session_key_file_stem(session_key: &str) -> String {
    let digest = session_key_digest(session_key);
    format!("{}-{}", sanitize_file_component(session_key), &digest[..8])
}

fn session_key_digest(session_key: &str) -> String {
    use sha2::Digest;

    let mut hasher = sha2::Sha256::new();
    hasher.update(session_key.as_bytes());
    hex::encode(hasher.finalize())
}

#[derive(serde::Deserialize)]
struct LaunchArtifactProviderHint {
    provider: String,
}

#[derive(Debug)]
pub enum IoError {
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl std::fmt::Display for IoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IoError::Io(e) => write!(f, "io: {e}"),
            IoError::Json(e) => write!(f, "json: {e}"),
        }
    }
}

impl From<std::io::Error> for IoError {
    fn from(e: std::io::Error) -> Self {
        IoError::Io(e)
    }
}

impl From<serde_json::Error> for IoError {
    fn from(e: serde_json::Error) -> Self {
        IoError::Json(e)
    }
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), IoError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(value)?;
    std::fs::write(path, json)?;
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, IoError> {
    match std::fs::read_to_string(path) {
        Ok(content) => Ok(Some(serde_json::from_str(&content)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(IoError::Io(e)),
    }
}

// ── Registry ─────────────────────────────────────────────────────────────────

pub fn load_registry(root: &Path) -> Result<Option<ProviderCliRegistry>, IoError> {
    read_json(&registry_path(root))
}

pub fn save_registry(root: &Path, registry: &ProviderCliRegistry) -> Result<(), IoError> {
    write_json(&registry_path(root), registry)
}

// ── Migration state ───────────────────────────────────────────────────────────

pub fn load_migration_state(
    root: &Path,
    provider: &str,
) -> Result<Option<ProviderCliMigrationState>, IoError> {
    read_json(&migration_state_path(root, provider))
}

pub fn save_migration_state(root: &Path, state: &ProviderCliMigrationState) -> Result<(), IoError> {
    write_json(&migration_state_path(root, &state.provider), state)
}

// ── Launch artifact ───────────────────────────────────────────────────────────

pub fn save_launch_artifact(root: &Path, artifact: &LaunchArtifact) -> Result<(), IoError> {
    let key = artifact.session_key.as_deref().unwrap_or("default");
    write_json(&launch_artifact_path(root, key), artifact)
}

pub fn load_launch_artifacts(root: &Path, provider: &str) -> Result<Vec<LaunchArtifact>, IoError> {
    let dir = launch_artifacts_dir(root);
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };

    let mut artifacts = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) => {
                let path_provider = launch_artifact_provider_hint_from_path(&path);
                if path_provider
                    .as_deref()
                    .is_some_and(|value| value != provider)
                {
                    continue;
                }
                return Err(error.into());
            }
        };
        if launch_artifact_provider_hint(&content)
            .as_deref()
            .is_some_and(|value| value != provider)
        {
            continue;
        }
        let artifact: LaunchArtifact = serde_json::from_str(&content)?;
        if artifact.provider == provider {
            artifacts.push(artifact);
        }
    }
    Ok(artifacts)
}

fn launch_artifact_provider_hint_from_path(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    ["codex", "claude"]
        .into_iter()
        .chain(
            crate::domain::provider::retired_provider_ids()
                .iter()
                .copied(),
        )
        .find(|provider| stem.starts_with(&format!("{provider}-")))
        .map(str::to_string)
}

fn launch_artifact_provider_hint(content: &str) -> Option<String> {
    serde_json::from_str::<LaunchArtifactProviderHint>(content)
        .map(|hint| hint.provider)
        .ok()
        .or_else(|| launch_artifact_provider_hint_from_malformed_json(content))
}

fn launch_artifact_provider_hint_from_malformed_json(content: &str) -> Option<String> {
    // `provider` is the first serialized field for launch artifacts, so partially written
    // artifacts usually still expose enough context to scope parse failures to one provider.
    let (_, after_key) = content.split_once("\"provider\"")?;
    let (_, after_colon) = after_key.split_once(':')?;
    let start = after_colon.find('"')?;
    let candidate = &after_colon[start..];
    let mut escaped = false;

    for (index, ch) in candidate.char_indices().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '"' => return serde_json::from_str::<String>(&candidate[..=index]).ok(),
            _ => {}
        }
    }

    None
}

// ── Smoke result ──────────────────────────────────────────────────────────────

pub fn save_smoke_result(root: &Path, result: &SmokeResult) -> Result<(), IoError> {
    write_json(
        &smoke_result_path(root, &result.provider, &result.channel),
        result,
    )
}

pub fn load_smoke_result(
    root: &Path,
    provider: &str,
    channel: &str,
) -> Result<Option<SmokeResult>, IoError> {
    read_json(&smoke_result_path(root, provider, channel))
}

/// Paths currently referenced by any active migration channel; these must
/// never be deleted by a cleanup pass.
#[derive(Debug, Default)]
pub struct RetentionSet {
    protected: Vec<PathBuf>,
}

impl RetentionSet {
    pub fn protect(&mut self, path: impl AsRef<Path>) {
        let p = path.as_ref().to_path_buf();
        if !self.protected.contains(&p) {
            self.protected.push(p);
        }
    }

    pub fn is_protected_or_contains_protected(&self, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        self.protected
            .iter()
            .any(|protected| protected == path || protected.starts_with(path))
    }
}

/// Build a retention set from a registry and migration state.
pub fn build_retention_set(
    registry: &ProviderCliRegistry,
    migration_states: &[ProviderCliMigrationState],
) -> RetentionSet {
    let mut set = RetentionSet::default();

    for channels in registry.providers.values() {
        for ch in [
            channels.current.as_ref(),
            channels.candidate.as_ref(),
            channels.default.as_ref(),
            channels.previous.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            set.protect(&ch.path);
            set.protect(&ch.canonical_path);
        }
    }

    for state in migration_states {
        for ch in [
            state.current_channel.as_ref(),
            state.candidate_channel.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            set.protect(&ch.path);
            set.protect(&ch.canonical_path);
        }
        if let Some(path) = state.rollback_target.as_deref() {
            set.protect(path);
            set.protect(preserved_previous_tree_path(Path::new(path)));
        }
    }

    set
}

/// Dry-run: list paths under `scan_dir` that are NOT in the retention set.
/// Does not delete anything.
pub fn cleanup_dry_run(scan_dir: &Path, set: &RetentionSet) -> std::io::Result<Vec<PathBuf>> {
    let mut candidates = Vec::new();
    let entries = match std::fs::read_dir(scan_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(candidates),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !set.is_protected_or_contains_protected(&path) {
            candidates.push(path);
        }
    }
    Ok(candidates)
}

//! Channel role projections and memory settings independent of Discord assembly.
pub mod config_projection;

use std::collections::{BTreeMap, HashSet};

use crate::domain::memory::{
    DEFAULT_MEMORY_CAPTURE_TIMEOUT_MS, DEFAULT_MEMORY_RECALL_TIMEOUT_MS, MemoryBackendKind,
    MemoryConfigOverride, ResolvedMemorySettings,
};
use crate::services::discord::org_schema;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

pub struct RoleProjection {
    pub role_id: String,
    pub prompt_file: String,
    pub provider: Option<ProviderKind>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub peer_agents_enabled: bool,
    pub auth_profile: String,
    pub memory: ResolvedMemorySettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredChannelBinding {
    pub channel_id: u64,
    pub owner_provider: ProviderKind,
    pub fallback_name: Option<String>,
}

pub fn list_registered_channel_bindings() -> Vec<RegisteredChannelBinding> {
    registered_channel_snapshot().0
}

pub fn registered_channel_snapshot() -> (Vec<RegisteredChannelBinding>, bool) {
    let org = org_schema::try_registered_channel_bindings();
    let complete = org.is_some();
    let mut bindings = BTreeMap::new();
    for binding in org.into_iter().flatten() {
        bindings.insert(binding.channel_id, binding);
    }
    let Some(config) = crate::config::runtime_config_optional() else {
        return (bindings.into_values().collect(), false);
    };
    for agent in &config.agents {
        for (provider_key, channel) in agent.channels.iter() {
            if !crate::config::retired_providers::binding_runs(provider_key, channel) {
                continue;
            }
            let Some(channel_id) = channel
                .channel_id()
                .and_then(|value| value.parse::<u64>().ok())
            else {
                continue;
            };
            let Some(owner_provider) =
                config_projection::binding_provider(agent, provider_key, channel)
                    .filter(ProviderKind::is_supported)
            else {
                continue;
            };
            let fallback_name = channel
                .channel_name()
                .or_else(|| channel.aliases().into_iter().next());
            bindings.insert(
                channel_id,
                RegisteredChannelBinding {
                    channel_id,
                    owner_provider,
                    fallback_name,
                },
            );
        }
    }

    (bindings.into_values().collect(), complete)
}

pub fn channels_owned_by_other_providers(
    bindings: &[RegisteredChannelBinding],
    provider: &str,
) -> HashSet<u64> {
    bindings
        .iter()
        .filter(|binding| binding.owner_provider.as_str() != provider)
        .map(|binding| binding.channel_id)
        .collect()
}

fn org_schema_path() -> Option<std::path::PathBuf> {
    crate::config::runtime_root().map(|root| crate::runtime_layout::org_schema_path(&root))
}

fn load_org_document() -> Option<crate::services::org_catalog::OrgSchema> {
    crate::services::org_catalog::load_runtime_document_at(org_schema_path().as_deref())
}

#[derive(Clone, Debug)]
pub struct SettingsChannel {
    channel: ChannelId,
    name: Option<String>,
    inherited: bool,
}

impl SettingsChannel {
    pub fn of(channel: ChannelId, name: Option<&str>) -> Self {
        let parent = config_projection::inherited_settings_parent(channel);
        Self::under(channel, name, parent.as_ref())
    }

    pub fn under(
        channel: ChannelId,
        name: Option<&str>,
        parent: Option<&(ChannelId, Option<String>)>,
    ) -> Self {
        let parent = parent
            .filter(|(id, name)| {
                config_projection::thread_inheritance_enabled(*id, name.as_deref())
            })
            .filter(|_| direct_role_binding(channel, name).is_none());
        let (channel, name) = match parent {
            Some((id, name)) => (*id, name.clone()),
            None => (channel, name.map(str::to_owned)),
        };
        Self {
            channel,
            name,
            inherited: parent.is_some(),
        }
    }

    pub fn inherited_parent(&self) -> Option<ChannelId> {
        self.inherited.then_some(self.channel)
    }

    pub fn key(&self) -> (ChannelId, Option<&str>) {
        (self.channel, self.name.as_deref())
    }
}

pub fn resolve_role_binding(settings: &SettingsChannel) -> Option<RoleProjection> {
    let (channel, name) = settings.key();
    direct_role_binding(channel, name)
}

pub fn direct_role_binding(
    channel_id: ChannelId,
    channel_name: Option<&str>,
) -> Option<RoleProjection> {
    if let Some(binding) = config_projection::config_role_binding(channel_id, channel_name) {
        return Some(binding);
    }
    if org_schema_path().is_some_and(|path| path.exists()) {
        if let Some(binding) = config_projection::org_role_binding(channel_id, channel_name) {
            return Some(binding);
        }
    }
    None
}

pub fn resolve_workspace(channel_id: ChannelId, channel_name: Option<&str>) -> Option<String> {
    if let Some(workspace) = config_projection::config_workspace(channel_id, channel_name) {
        return Some(workspace);
    }
    if org_schema_path().is_some_and(|path| path.exists()) {
        if let Some(workspace) = config_projection::org_workspace(channel_id, channel_name) {
            return Some(workspace);
        }
    }
    None
}

pub fn resolve_memory_settings(
    base: Option<&MemoryConfigOverride>,
    override_cfg: Option<&MemoryConfigOverride>,
) -> ResolvedMemorySettings {
    let merged = merge_memory_config(base, override_cfg);
    let configured = crate::config::runtime_root()
        .map(|root| crate::runtime_layout::load_memory_backend(&root).backend);
    let requested = requested_backend(merged.backend.as_deref(), configured.as_deref());
    let active = matches!(requested, "auto" | "memento")
        && crate::services::memory::backend_is_active(MemoryBackendKind::Memento);
    // A failed explicit request has always made a second, fresh state observation.
    let unavailable_state = if requested == "memento" && !active {
        crate::services::memory::backend_state(MemoryBackendKind::Memento)
            .map(|state| (state.configured, state.consecutive_failures))
    } else {
        None
    };
    settings_for_backend(
        &merged,
        requested,
        BackendAvailability {
            active,
            unavailable_state,
        },
    )
}

pub fn resolve_agent_memory_settings(
    agent: Option<&crate::config::AgentDef>,
) -> ResolvedMemorySettings {
    ResolvedMemorySettings {
        memory_group: agent.and_then(|agent| agent.memory_group.clone()),
        ..resolve_memory_settings(None, None)
    }
}

pub fn memory_settings_for_binding(
    memory: Option<&ResolvedMemorySettings>,
) -> ResolvedMemorySettings {
    memory
        .cloned()
        .unwrap_or_else(|| resolve_memory_settings(None, None))
}

#[derive(Clone, Copy, Default)]
struct BackendAvailability {
    pub active: bool,
    pub unavailable_state: Option<(bool, u8)>,
}

const MIN_MEMORY_RECALL_TIMEOUT_MS: u64 = 100;
const MAX_MEMORY_RECALL_TIMEOUT_MS: u64 = 2_000;
const MIN_MEMORY_CAPTURE_TIMEOUT_MS: u64 = 500;
const MAX_MEMORY_CAPTURE_TIMEOUT_MS: u64 = 30_000;

fn clamp_timeout(name: &str, value: u64, min: u64, max: u64, default: u64) -> u64 {
    let clamped = value.clamp(min, max);
    if value != clamped {
        eprintln!(
            "  [memory] Warning: {name}={} is out of range; clamping to {clamped}",
            value
        );
    }
    if clamped == 0 { default } else { clamped }
}

fn normalize_memory_backend_name(raw: Option<&str>) -> Option<&'static str> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => None,
        Some(value) if value.eq_ignore_ascii_case("auto") => Some("auto"),
        Some(value) if value.eq_ignore_ascii_case("file") => Some("file"),
        Some(value) if value.eq_ignore_ascii_case("local") => Some("file"),
        Some(value) if value.eq_ignore_ascii_case("mem0") => Some("file"),
        Some(value) if value.eq_ignore_ascii_case("memento") => Some("memento"),
        Some(value) => {
            eprintln!(
                "  [memory] Warning: unknown memory.backend '{value}', falling back to auto-detect"
            );
            None
        }
    }
}

fn requested_backend(raw: Option<&str>, configured: Option<&str>) -> &'static str {
    normalize_memory_backend_name(raw)
        .or_else(|| normalize_memory_backend_name(configured))
        .unwrap_or("auto")
}

struct ResolvedBackend {
    kind: MemoryBackendKind,
    memento_fallback: bool,
}

fn resolve_memory_backend(requested: &str, availability: BackendAvailability) -> ResolvedBackend {
    match requested {
        "auto" => ResolvedBackend {
            kind: if availability.active {
                MemoryBackendKind::Memento
            } else {
                MemoryBackendKind::File
            },
            memento_fallback: false,
        },
        "memento" => resolve_explicit_memory_backend(MemoryBackendKind::Memento, availability),
        _ => ResolvedBackend {
            kind: MemoryBackendKind::File,
            memento_fallback: false,
        },
    }
}

fn resolve_explicit_memory_backend(
    kind: MemoryBackendKind,
    availability: BackendAvailability,
) -> ResolvedBackend {
    if availability.active {
        return ResolvedBackend {
            kind,
            memento_fallback: false,
        };
    }
    if let Some((configured, consecutive_failures)) = availability.unavailable_state {
        eprintln!(
            "  [memory] Warning: requested backend '{}' unavailable (configured={}, failures={}); falling back to file",
            kind.as_str(),
            configured,
            consecutive_failures
        );
    } else {
        eprintln!(
            "  [memory] Warning: requested backend '{}' unavailable; falling back to file",
            kind.as_str()
        );
    }
    ResolvedBackend {
        kind: MemoryBackendKind::File,
        memento_fallback: kind == MemoryBackendKind::Memento,
    }
}

fn merge_memory_config(
    base: Option<&MemoryConfigOverride>,
    override_cfg: Option<&MemoryConfigOverride>,
) -> MemoryConfigOverride {
    MemoryConfigOverride {
        backend: override_cfg
            .and_then(|cfg| cfg.backend.clone())
            .or_else(|| base.and_then(|cfg| cfg.backend.clone())),
        recall_timeout_ms: override_cfg
            .and_then(|cfg| cfg.recall_timeout_ms)
            .or_else(|| base.and_then(|cfg| cfg.recall_timeout_ms)),
        capture_timeout_ms: override_cfg
            .and_then(|cfg| cfg.capture_timeout_ms)
            .or_else(|| base.and_then(|cfg| cfg.capture_timeout_ms)),
    }
}

fn settings_for_backend(
    merged: &MemoryConfigOverride,
    requested: &str,
    availability: BackendAvailability,
) -> ResolvedMemorySettings {
    let resolved_backend = resolve_memory_backend(requested, availability);
    ResolvedMemorySettings {
        memory_group: None,
        backend: resolved_backend.kind,
        memento_fallback: resolved_backend.memento_fallback,
        recall_timeout_ms: clamp_timeout(
            "memory.recall_timeout_ms",
            merged
                .recall_timeout_ms
                .unwrap_or(DEFAULT_MEMORY_RECALL_TIMEOUT_MS),
            MIN_MEMORY_RECALL_TIMEOUT_MS,
            MAX_MEMORY_RECALL_TIMEOUT_MS,
            DEFAULT_MEMORY_RECALL_TIMEOUT_MS,
        ),
        capture_timeout_ms: clamp_timeout(
            "memory.capture_timeout_ms",
            merged
                .capture_timeout_ms
                .unwrap_or(DEFAULT_MEMORY_CAPTURE_TIMEOUT_MS),
            MIN_MEMORY_CAPTURE_TIMEOUT_MS,
            MAX_MEMORY_CAPTURE_TIMEOUT_MS,
            DEFAULT_MEMORY_CAPTURE_TIMEOUT_MS,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::snapshot_reader_support::{Fixture, isolated};

    #[test]
    fn binding_provider_uses_channel_key_before_agent_default() {
        let agent: crate::config::AgentDef = serde_yaml::from_str(
            "id: test-agent\nname: Test\nprovider: claude\nchannels:\n  codex: {id: '9041'}\n",
        )
        .unwrap();
        let channel = agent.channels.get("codex").unwrap();

        assert_eq!(
            config_projection::binding_provider(&agent, "codex", channel),
            Some(ProviderKind::Codex)
        );
    }

    #[test]
    fn config_snapshot_precedes_org_then_reload_exposes_org_overrides() {
        isolated(|| {
            let fixture = Fixture::new();
            fixture.install(
                "agents:\n  - id: yaml-agent\n    name: YAML\n    provider: codex\n    channels:\n      codex: {id: '9041', workspace: '~/r04-yaml', reasoning_effort: xhigh}\n",
                "agents: []\n",
            );
            let org = crate::runtime_layout::org_schema_path(fixture.root());
            std::fs::write(
                &org,
                r#"
version: 1
prompts_root: ~/r04-prompts
agents:
  org-agent:
    display_name: Org
    provider: claude
    model: agent-model
    workspace: ~/r04-agent
    peer_agents: true
    memory: {backend: file, recall_timeout_ms: 1100, capture_timeout_ms: 9000}
channels:
  by_id:
    '9041':
      agent: org-agent
      provider: codex
      model: channel-model
      workspace: ~/r04-channel
      peer_agents: false
      memory: {recall_timeout_ms: 1200}
  by_name:
    enabled: true
    mappings:
      org-alias: {agent: org-agent}
"#,
            )
            .unwrap();
            let channel = ChannelId::new(9041);
            let home = dirs::home_dir().unwrap();
            let binding = direct_role_binding(channel, None).unwrap();
            assert_eq!(binding.role_id, "yaml-agent");
            assert_eq!(binding.provider, Some(ProviderKind::Codex));
            assert_eq!(binding.reasoning_effort.as_deref(), Some("xhigh"));
            assert_eq!(
                resolve_workspace(channel, None).unwrap(),
                home.join("r04-yaml").display().to_string()
            );
            fixture.reload();
            let binding = direct_role_binding(channel, Some("org-alias")).unwrap();
            assert_eq!(binding.role_id, "org-agent");
            assert_eq!(binding.provider, Some(ProviderKind::Codex));
            assert_eq!(binding.model.as_deref(), Some("channel-model"));
            assert!(!binding.peer_agents_enabled);
            assert_eq!(
                binding.prompt_file,
                format!(
                    "{}/agents/org-agent/IDENTITY.md",
                    home.join("r04-prompts").display()
                )
            );
            assert_eq!(binding.memory.recall_timeout_ms, 1200);
            assert_eq!(binding.memory.capture_timeout_ms, 9000);
            assert_eq!(
                resolve_workspace(channel, None).unwrap(),
                home.join("r04-channel").display().to_string()
            );
            let named = direct_role_binding(ChannelId::new(9042), Some("org-alias")).unwrap();
            assert_eq!(named.provider, Some(ProviderKind::Claude));
            assert_eq!(named.model.as_deref(), Some("agent-model"));
            assert!(named.peer_agents_enabled);
            assert_eq!(
                resolve_workspace(ChannelId::new(9042), Some("org-alias")).unwrap(),
                home.join("r04-agent").display().to_string()
            );
            std::fs::write(&org, "version: [").unwrap();
            assert!(direct_role_binding(channel, None).is_none());
            assert!(resolve_workspace(channel, None).is_none());
        });
    }

    #[test]
    fn config_id_beats_alias_and_workspace_and_prompt_defaults_are_preserved() {
        isolated(|| {
            let fixture = Fixture::new();
            let yaml = r#"
agents:
  - id: alias-agent
    name: Alias
    provider: claude
    channels:
      claude: {name: shared, workspace: '~\r04-alias'}
  - id: id-agent
    name: Explicit
    provider: codex
    channels:
      codex: {id: '9051', name: shared, workspace: '~/r04-explicit', prompt_file: '~/r04-explicit.md'}
  - id: legacy-agent
    name: Legacy
    provider: claude
    channels:
      claude: legacy-name
"#;
            fixture.install(yaml, yaml);
            let home = dirs::home_dir().unwrap();
            assert_eq!(
                direct_role_binding(ChannelId::new(9051), Some("shared"))
                    .unwrap()
                    .role_id,
                "id-agent"
            );
            assert_eq!(
                resolve_workspace(ChannelId::new(9051), Some("shared")).unwrap(),
                home.join("r04-explicit").display().to_string()
            );
            assert_eq!(
                direct_role_binding(ChannelId::new(9051), None)
                    .unwrap()
                    .prompt_file,
                home.join("r04-explicit.md").display().to_string()
            );
            assert_eq!(
                resolve_workspace(ChannelId::new(9052), Some(" shared ")).unwrap(),
                home.join("r04-alias").display().to_string()
            );
            assert!(direct_role_binding(ChannelId::new(9052), Some("unknown")).is_none());
            let legacy = ChannelId::new(9053);
            assert_eq!(
                resolve_workspace(legacy, Some("legacy-name")).unwrap(),
                fixture
                    .root()
                    .join("workspaces")
                    .join("legacy-agent")
                    .display()
                    .to_string()
            );
            let agents = crate::runtime_layout::managed_agents_root(fixture.root());
            let canonical = agents.join("legacy-agent").join("IDENTITY.md");
            assert_eq!(
                direct_role_binding(legacy, Some("legacy-name"))
                    .unwrap()
                    .prompt_file,
                canonical.display().to_string()
            );
            std::fs::create_dir_all(&agents).unwrap();
            let flat = agents.join("legacy-agent.prompt.md");
            std::fs::write(&flat, "legacy identity").unwrap();
            assert_eq!(
                direct_role_binding(legacy, Some("legacy-name"))
                    .unwrap()
                    .prompt_file,
                flat.display().to_string()
            );
            std::fs::create_dir_all(canonical.parent().unwrap()).unwrap();
            std::fs::write(&canonical, "canonical identity").unwrap();
            assert_eq!(
                direct_role_binding(legacy, Some("legacy-name"))
                    .unwrap()
                    .prompt_file,
                canonical.display().to_string()
            );
        });
    }

    #[test]
    fn memory_backend_availability_is_observed_again_for_each_resolution() {
        isolated(|| {
            let runtime = crate::config::TestRuntimeRootGuard::new();
            let path = crate::runtime_layout::memory_backend_path(runtime.path());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, serde_json::json!({
                "version": 2, "backend": "memento",
                "mcp": {"endpoint": "http://127.0.0.1:9040", "access_key_env": "R04_TEST_MEMENTO_KEY"}
            }).to_string()).unwrap();
            let key = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "R04_TEST_MEMENTO_KEY",
                std::path::Path::new("fixture-key"),
            );
            let bound = resolve_memory_settings(None, None);
            assert_eq!(bound.backend, MemoryBackendKind::Memento);
            assert!(!bound.memento_fallback);
            {
                let _missing = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock(
                    "R04_TEST_MEMENTO_KEY",
                );
                let fallback = resolve_memory_settings(None, None);
                assert_eq!(fallback.backend, MemoryBackendKind::File);
                assert!(fallback.memento_fallback);
                let auto = resolve_memory_settings(
                    None,
                    Some(&MemoryConfigOverride {
                        backend: Some("auto".into()),
                        ..Default::default()
                    }),
                );
                assert_eq!(auto.backend, MemoryBackendKind::File);
                assert!(!auto.memento_fallback);
                assert_eq!(memory_settings_for_binding(Some(&bound)), bound);
            }
            assert_eq!(
                resolve_memory_settings(None, None).backend,
                MemoryBackendKind::Memento
            );
            let clamped = resolve_memory_settings(
                None,
                Some(&MemoryConfigOverride {
                    backend: Some("file".into()),
                    recall_timeout_ms: Some(0),
                    capture_timeout_ms: Some(u64::MAX),
                }),
            );
            assert_eq!(
                (clamped.recall_timeout_ms, clamped.capture_timeout_ms),
                (100, 30000)
            );
            drop(key);
        });
    }
}

#[cfg(test)]
mod memory_policy_tests {
    use super::*;

    #[test]
    fn memory_overrides_merge_per_field_and_clamp_both_timeout_boundaries() {
        let base = MemoryConfigOverride {
            backend: Some("memento".into()),
            recall_timeout_ms: Some(1500),
            capture_timeout_ms: Some(8000),
        };
        let channel = MemoryConfigOverride {
            backend: Some("file".into()),
            recall_timeout_ms: None,
            capture_timeout_ms: Some(9000),
        };
        let merged = merge_memory_config(Some(&base), Some(&channel));
        let settings = settings_for_backend(
            &merged,
            requested_backend(merged.backend.as_deref(), Some("memento")),
            BackendAvailability::default(),
        );
        assert_eq!(settings.backend, MemoryBackendKind::File);
        assert!(!settings.memento_fallback);
        assert_eq!(
            (settings.recall_timeout_ms, settings.capture_timeout_ms),
            (1500, 9000)
        );
        for (recall, capture, expected) in [
            (0, 0, (100, 500)),
            (99, 499, (100, 500)),
            (100, 500, (100, 500)),
            (2000, 30000, (2000, 30000)),
            (2001, 30001, (2000, 30000)),
            (u64::MAX, u64::MAX, (2000, 30000)),
        ] {
            let settings = settings_for_backend(
                &MemoryConfigOverride {
                    recall_timeout_ms: Some(recall),
                    capture_timeout_ms: Some(capture),
                    ..Default::default()
                },
                "file",
                BackendAvailability::default(),
            );
            assert_eq!(
                (settings.recall_timeout_ms, settings.capture_timeout_ms),
                expected
            );
        }
        let defaults = settings_for_backend(
            &MemoryConfigOverride::default(),
            "file",
            BackendAvailability::default(),
        );
        assert_eq!(
            (defaults.recall_timeout_ms, defaults.capture_timeout_ms),
            (500, 5000)
        );
    }

    #[test]
    fn backend_aliases_unknown_values_and_explicit_fallback_remain_distinct() {
        for name in ["file", " FILE ", "local", "MEM0"] {
            assert_eq!(requested_backend(Some(name), Some("memento")), "file");
        }
        assert_eq!(requested_backend(Some("MEMENTO"), Some("file")), "memento");
        assert_eq!(
            requested_backend(Some("unrecognized"), Some("file")),
            "file"
        );
        assert_eq!(requested_backend(Some(" "), Some("unrecognized")), "auto");
        for state in [None, Some((true, 3)), Some((false, 0))] {
            let availability = BackendAvailability {
                active: false,
                unavailable_state: state,
            };
            let explicit =
                settings_for_backend(&MemoryConfigOverride::default(), "memento", availability);
            assert_eq!(explicit.backend, MemoryBackendKind::File);
            assert!(explicit.memento_fallback);
            let auto = settings_for_backend(&MemoryConfigOverride::default(), "auto", availability);
            assert_eq!(auto.backend, MemoryBackendKind::File);
            assert!(!auto.memento_fallback);
        }
        let active = settings_for_backend(
            &MemoryConfigOverride::default(),
            "memento",
            BackendAvailability {
                active: true,
                unavailable_state: None,
            },
        );
        assert_eq!(active.backend, MemoryBackendKind::Memento);
        assert!(!active.memento_fallback);
    }
}

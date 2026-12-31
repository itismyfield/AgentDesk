use crate::domain::memory::MemoryConfigOverride;
use crate::domain::provider::ProviderKind;
use crate::services::provider_auth_profile::fallback::{self, FallbackPolicyRuntime};
use crate::services::provider_auth_profile::{
    AuthProfileError, ProviderAuthProfileDef, validate_catalog,
};
use serde::Deserialize;
use std::{collections::HashMap, path::Path};

#[derive(Debug, Deserialize)]
pub struct OrgSchema {
    #[serde(default)]
    pub provider_auth_fallbacks: HashMap<String, fallback::FallbackPolicy>,
    #[serde(rename = "version")]
    pub _version: u32,
    #[serde(rename = "name")]
    pub _name: Option<String>,
    #[serde(rename = "shared_prompt")]
    pub _shared_prompt: Option<String>,
    pub prompts_root: Option<String>,
    #[serde(rename = "skills_root")]
    pub _skills_root: Option<String>,
    pub agents: HashMap<String, AgentDef>,
    pub channels: Option<ChannelsConfig>,
    pub suffix_map: Option<HashMap<String, String>>,
    #[serde(default)]
    pub provider_auth_profiles: Option<HashMap<String, ProviderAuthProfileDef>>,
    #[serde(default)]
    pub provider_auth_primary_profiles: Option<HashMap<String, String>>,
}

#[derive(Debug, Deserialize)]
pub struct AgentDef {
    pub display_name: String,
    pub prompt_file: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub workspace: Option<String>,
    pub peer_agents: Option<bool>,
    #[serde(default)]
    pub auth_profile: Option<String>,
    #[serde(default)]
    pub memory: Option<MemoryConfigOverride>,
}

#[derive(Debug, Deserialize)]
pub struct ChannelsConfig {
    pub by_id: Option<HashMap<String, ChannelBinding>>,
    pub by_name: Option<ChannelsByName>,
}

#[derive(Debug, Deserialize)]
pub struct ChannelBinding {
    pub agent: String,
    pub workspace: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub peer_agents: Option<bool>,
    #[serde(default)]
    pub auth_profile: Option<String>,
    #[serde(default)]
    pub memory: Option<MemoryConfigOverride>,
}

#[derive(Debug, Deserialize)]
pub struct ChannelsByName {
    pub enabled: Option<bool>,
    pub mappings: Option<HashMap<String, ChannelBinding>>,
}

pub fn parse_org_schema(content: &str) -> Result<OrgSchema, String> {
    let schema = decode_org_schema(content)?;
    validate_org_schema(&schema, PinPolicy::Strict)?;
    Ok(schema)
}

fn decode_org_schema(content: &str) -> Result<OrgSchema, String> {
    let mut schema =
        serde_yaml::from_str(content).map_err(|error| format!("org schema yaml: {error}"))?;
    drop_retired_provider_auth(&mut schema);
    Ok(schema)
}

pub(super) fn other_provider<'a>(
    id: &str,
    provider: Option<&str>,
    profiles: Option<&'a HashMap<String, ProviderAuthProfileDef>>,
) -> Option<&'a str> {
    let actual = &profiles?.get(id.trim())?.provider;
    (ProviderKind::from_str(actual)? != ProviderKind::from_str(provider?)?).then_some(actual)
}

pub(in crate::services) fn validate_pin(
    provider: Option<&str>,
    id: Option<&str>,
    catalog: &HashMap<String, ProviderAuthProfileDef>,
) -> Result<(), AuthProfileError> {
    if let (Some(expected), Some(id)) = (provider, id)
        && let Some(actual) = other_provider(id, provider, Some(catalog))
    {
        return Err(AuthProfileError::ProviderMismatch {
            profile_id: id.trim().into(),
            expected: expected.into(),
            actual: actual.into(),
        });
    }
    Ok(())
}

enum PinPolicy<'a> {
    Strict,
    Runtime,
    Edit(&'a Path),
}

pub(in crate::services) fn validate_org_edit(path: &Path, rendered: &str) -> Result<(), String> {
    validate_org_schema(&decode_org_schema(rendered)?, PinPolicy::Edit(path))
}

#[derive(Hash, PartialEq, Eq)]
struct PinLocation<'a> {
    section: &'static str,
    name: &'a str,
    agent: &'a str,
}

fn invalid_pins(schema: &OrgSchema) -> HashMap<PinLocation<'_>, AuthProfileError> {
    let mut errors = HashMap::new();
    let Some(catalog) = &schema.provider_auth_profiles else {
        return errors;
    };
    let mut check = |section, name, agent, provider, id| {
        if let Err(error) = validate_pin(provider, id, catalog) {
            errors.insert(
                PinLocation {
                    section,
                    name,
                    agent,
                },
                error,
            );
        }
    };
    for (name, agent) in &schema.agents {
        check(
            "agents",
            name.as_str(),
            name.as_str(),
            agent.provider.as_deref(),
            agent.auth_profile.as_deref(),
        );
    }
    if let Some(channels) = &schema.channels {
        let named = channels
            .by_name
            .as_ref()
            .and_then(|names| names.mappings.as_ref());
        for (section, bindings) in [("by_id", channels.by_id.as_ref()), ("by_name", named)] {
            for (name, binding) in bindings.into_iter().flatten() {
                let provider = binding
                    .provider
                    .as_deref()
                    .or_else(|| schema.agents.get(&binding.agent)?.provider.as_deref());
                check(
                    section,
                    name.as_str(),
                    binding.agent.as_str(),
                    provider,
                    binding.auth_profile.as_deref(),
                );
            }
        }
    }
    errors
}

fn validate_org_schema(schema: &OrgSchema, pins: PinPolicy<'_>) -> Result<(), String> {
    if let Some(catalog) = schema.provider_auth_profiles.as_ref() {
        validate_catalog(catalog).map_err(|error| error.to_string())?;
    }
    let empty_catalog = HashMap::new();
    let catalog = schema
        .provider_auth_profiles
        .as_ref()
        .unwrap_or(&empty_catalog);
    let mut errors = invalid_pins(schema);
    if let PinPolicy::Edit(path) = pins
        && !errors.is_empty()
        && path.exists()
    {
        let original =
            decode_org_schema(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)?;
        let prior = invalid_pins(&original);
        errors.retain(|location, error| prior.get(location) != Some(error));
    }
    for (location, error) in errors {
        let binding = location.name;
        if !matches!(pins, PinPolicy::Runtime) {
            return Err(format!("{binding}: {error}"));
        }
        tracing::error!(binding, %error, "org account binding rejected");
    }
    for (name, policy) in &schema.provider_auth_fallbacks {
        let provider = crate::services::provider_auth_profile::intern_provider(name)
            .map_err(|error| error.to_string())?;
        if name != provider.as_str() {
            return Err(format!(
                "profile fallback provider must use canonical name '{}'",
                provider.as_str()
            ));
        }
        policy.validate(&provider, catalog)?;
    }
    if let Some(primary) = schema.provider_auth_primary_profiles.as_ref() {
        for (provider, profile_id) in primary {
            let kind = ProviderKind::from_str(provider)
                .ok_or_else(|| format!("unknown primary profile provider '{provider}'"))?;
            if profile_id == "default" {
                continue;
            }
            let profile = catalog.get(profile_id).ok_or_else(|| {
                format!(
                    "provider primary '{provider}' references unknown auth_profile '{profile_id}'"
                )
            })?;
            if !profile.provider.eq_ignore_ascii_case(kind.as_str()) {
                return Err(format!(
                    "provider primary '{provider}' auth_profile '{profile_id}' belongs to '{}'",
                    profile.provider
                ));
            }
        }
    }
    Ok(())
}

pub struct RegistrationDocument(OrgSchema);

impl RegistrationDocument {
    pub fn decode(content: &str) -> Result<Self, String> {
        decode_org_schema(content).map(Self)
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_org_schema(&self.0, PinPolicy::Strict)
    }

    pub fn validated_channels(
        &self,
    ) -> Result<impl Iterator<Item = (u64, ProviderKind)> + '_, String> {
        self.validate()?;
        let bindings = self
            .0
            .channels
            .as_ref()
            .and_then(|channels| channels.by_id.as_ref());
        Ok(bindings
            .into_iter()
            .flatten()
            .filter_map(move |(id, binding)| {
                let id = id.parse().ok()?;
                let provider = binding
                    .provider
                    .as_deref()
                    .or_else(|| self.0.agents.get(&binding.agent)?.provider.as_deref())
                    .and_then(ProviderKind::from_str)
                    .filter(ProviderKind::is_supported)?;
                Some((id, provider))
            }))
    }
}

fn drop_retired_provider_auth(schema: &mut OrgSchema) {
    let retired = |raw: &str| crate::domain::provider::retired_provider_id(raw).is_some();
    schema
        .provider_auth_fallbacks
        .retain(|name, _| !retired(name));
    if let Some(primary) = schema.provider_auth_primary_profiles.as_mut() {
        primary.retain(|name, _| !retired(name));
    }
    if let Some(catalog) = schema.provider_auth_profiles.as_mut() {
        catalog.retain(|_, profile| !retired(&profile.provider));
    }
}

pub(in crate::services) fn read_document_at(path: &Path) -> Result<Option<OrgSchema>, String> {
    crate::config::test_instance::environment::validate_path(path)?;
    match std::fs::read_to_string(path) {
        Ok(content) => decode_org_schema(&content)
            .and_then(|schema| {
                validate_org_schema(&schema, PinPolicy::Runtime)?;
                Ok(schema)
            })
            .map(Some)
            .map_err(|error| format!("org schema rejected: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read org schema '{}': {error}", path.display())),
    }
}

pub(in crate::services) fn load_runtime_document_at(path: Option<&Path>) -> Option<OrgSchema> {
    let schema = read_document_at(path?).unwrap_or_else(|error| {
        tracing::error!("{error}");
        None
    })?;
    if let Some(agent) = unknown_channel_agent(&schema) {
        tracing::error!(agent, "org.yaml channel references an unknown agent");
        return None;
    }
    Some(schema)
}

fn unknown_channel_agent(schema: &OrgSchema) -> Option<&str> {
    let channels = schema.channels.as_ref()?.by_id.as_ref()?;
    channels
        .values()
        .map(|binding| binding.agent.as_str())
        .find(|agent| !schema.agents.contains_key(*agent))
}

pub(in crate::services) fn fallback_candidates(
    policy: &fallback::FallbackPolicy,
    provider: &ProviderKind,
    primary: &str,
    catalog: &HashMap<String, ProviderAuthProfileDef>,
) -> Vec<String> {
    policy.candidates(provider, primary, catalog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_and_auth_reads_preserve_missing_malformed_and_unknown_agent_results() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("org.yaml");
        assert!(load_runtime_document_at(None).is_none());
        for (content, auth_result, runtime_present) in [
            (None, "missing", false),
            (Some("agents: [broken"), "error", false),
            (
                Some("version: 1\nagents: {}\nprovider_auth_primary_profiles: {codex: missing}\n"),
                "error",
                false,
            ),
            (
                Some(
                    "version: 1\nagents:\n  coder: {display_name: Coder, provider: codex}\nchannels:\n  by_id:\n    '42': {agent: missing}\n",
                ),
                "present",
                false,
            ),
            (
                Some(
                    "version: 1\nagents:\n  coder:\n    display_name: Coder\n    provider: codex\n    recovery: {enabled: true, fallback_agent_id: missing}\nchannels:\n  by_id:\n    '42': {agent: coder, recovery: {enabled: false}}\n",
                ),
                "present",
                true,
            ),
            (
                Some(
                    "version: 1\nagents:\n  coder: {display_name: Coder, provider: codex, auth_profile: default}\nchannels:\n  by_id:\n    '42': {agent: coder, auth_profile: default}\nprovider_auth_primary_profiles: {codex: default}\nprovider_auth_fallbacks:\n  codex: {enabled: false}\n",
                ),
                "present",
                true,
            ),
        ] {
            if let Some(content) = content {
                std::fs::write(&path, content).unwrap();
            }
            let auth = crate::services::org_catalog::read_auth_catalog_at(&path);
            match auth_result {
                "missing" => assert!(auth.unwrap().is_none()),
                "error" => assert!(auth.is_err()),
                _ => assert!(auth.unwrap().is_some()),
            }
            let runtime = load_runtime_document_at(Some(&path));
            assert_eq!(runtime.is_some(), runtime_present, "{content:?}");
            if let Some(runtime) = runtime {
                let runtime = crate::services::org_catalog::AuthCatalogSnapshot::from(runtime);
                let auth = crate::services::org_catalog::read_auth_catalog_at(&path)
                    .unwrap()
                    .unwrap();
                assert_eq!(runtime.profiles, auth.profiles);
                assert_eq!(runtime.primary_profiles, auth.primary_profiles);
                assert_eq!(runtime.fallback_policies, auth.fallback_policies);
                let bindings = |snapshot: crate::services::org_catalog::AuthCatalogSnapshot| {
                    let mut rows: Vec<_> = snapshot
                        .bindings
                        .into_iter()
                        .map(|b| {
                            (
                                b.agent_id,
                                b.channel_id,
                                b.provider,
                                b.agent_profile,
                                b.channel_profile,
                            )
                        })
                        .collect();
                    rows.sort();
                    rows
                };
                assert_eq!(bindings(runtime), bindings(auth));
            }
        }
        assert!(crate::services::org_catalog::read_auth_catalog_at(dir.path()).is_err());
        assert!(load_runtime_document_at(Some(dir.path())).is_none());
    }
}

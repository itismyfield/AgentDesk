//! Provider auth persistence. Selection and recovery side effects belong to callers.
use std::path::Path;

use super::{ProviderAuthProfileDef, validate_profile_def};

pub mod document;
use document::{ORG_PROFILE_WRITE_LOCK, load_org_document, org_yaml_path, persist_org_document};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub enum WriteError {
    NotFound(String),
    StillBound(String),
    Other(String),
}

impl From<String> for WriteError {
    fn from(message: String) -> Self {
        Self::Other(message)
    }
}

pub fn set_provider_primary_profile(provider: &str, profile_id: &str) -> Result<(), String> {
    set_provider_primary_profile_at(&org_yaml_path()?, provider, profile_id)
}

pub fn set_provider_primary_profile_at(
    org_path: &Path,
    provider: &str,
    profile_id: &str,
) -> Result<(), String> {
    let provider = provider.trim().to_ascii_lowercase();
    let profile_id = profile_id.trim();
    let _guard = ORG_PROFILE_WRITE_LOCK
        .lock()
        .map_err(|_| "org profile writer lock poisoned".to_string())?;
    let mut document = load_org_document(org_path)?;
    if profile_id.is_empty() || profile_id == "default" {
        document.provider_auth_primary_profiles.remove(&provider);
        return persist_org_document(org_path, &document);
    }
    let Some(profile) = document.provider_auth_profiles.get(profile_id) else {
        return Err(format!("unknown auth_profile '{profile_id}'"));
    };
    if !profile.provider.eq_ignore_ascii_case(&provider) {
        return Err(format!(
            "auth_profile '{profile_id}' provider '{}' does not match provider '{provider}'",
            profile.provider
        ));
    }
    document
        .provider_auth_primary_profiles
        .insert(provider, profile_id.to_string());
    persist_org_document(org_path, &document)
}

pub fn append_provider_auth_profile(
    profile_id: &str,
    def: ProviderAuthProfileDef,
) -> Result<(), String> {
    append_provider_auth_profile_at(&org_yaml_path()?, profile_id, def)
}

pub fn append_provider_auth_profile_at(
    org_path: &Path,
    profile_id: &str,
    def: ProviderAuthProfileDef,
) -> Result<(), String> {
    validate_profile_def(profile_id, &def).map_err(|error| error.to_string())?;
    let _guard = ORG_PROFILE_WRITE_LOCK
        .lock()
        .map_err(|_| "org profile writer lock poisoned".to_string())?;
    let mut document = load_org_document(org_path)?;
    if let Some(existing) = document.provider_auth_profiles.get(profile_id) {
        if existing == &def {
            return Ok(());
        }
        return Err(format!("auth profile '{profile_id}' already exists"));
    }
    document
        .provider_auth_profiles
        .insert(profile_id.to_string(), def);
    persist_org_document(org_path, &document)
}

enum Binding<'a> {
    Agent(&'a str),
    Channel(&'a str),
}

pub fn set_agent_auth_profile(role_id: &str, auth_profile: Option<&str>) -> Result<(), WriteError> {
    bind_at(&org_yaml_path()?, Binding::Agent(role_id), auth_profile)
}

pub fn set_agent_auth_profile_at(
    org_path: &Path,
    role_id: &str,
    auth_profile: Option<&str>,
) -> Result<(), String> {
    bind_at(org_path, Binding::Agent(role_id), auth_profile).map_err(|e| e.to_string())
}

pub fn set_channel_auth_profile(
    channel_id: &str,
    auth_profile: Option<&str>,
) -> Result<(), WriteError> {
    bind_at(
        &org_yaml_path()?,
        Binding::Channel(channel_id),
        auth_profile,
    )
}

pub fn set_channel_auth_profile_at(
    org_path: &Path,
    channel_id: &str,
    auth_profile: Option<&str>,
) -> Result<(), String> {
    bind_at(org_path, Binding::Channel(channel_id), auth_profile).map_err(|e| e.to_string())
}

fn bind_at(path: &Path, target: Binding<'_>, auth_profile: Option<&str>) -> Result<(), WriteError> {
    let _guard = ORG_PROFILE_WRITE_LOCK
        .lock()
        .map_err(|_| "org profile writer lock poisoned".to_string())?;
    let mut document = load_org_document(path)?;
    let missing = |kind: &str, id: &str| {
        WriteError::NotFound(format!("{kind} '{id}' not found in '{}'", path.display()))
    };
    let (kind, id, provider, slot) = match target {
        Binding::Agent(id) => {
            let agent = document
                .agents
                .get_mut(id)
                .ok_or_else(|| missing("agent", id))?;
            (
                "agent",
                id,
                agent.provider.as_deref(),
                &mut agent.auth_profile,
            )
        }
        Binding::Channel(id) => {
            let channel = document
                .channels
                .as_mut()
                .and_then(|channels| channels.by_id.get_mut(id))
                .ok_or_else(|| missing("channel", id))?;
            let provider = channel.provider.as_deref().or_else(|| {
                document
                    .agents
                    .get(&channel.agent)
                    .and_then(|agent| agent.provider.as_deref())
            });
            ("channel", id, provider, &mut channel.auth_profile)
        }
    };
    let next = auth_profile
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(profile_id) = next.filter(|value| *value != "default") {
        let profile = document
            .provider_auth_profiles
            .get(profile_id)
            .ok_or_else(|| format!("unknown auth_profile '{profile_id}'"))?;
        if let Some(provider) = provider
            && !profile.provider.eq_ignore_ascii_case(provider)
        {
            return Err(format!(
                "auth_profile '{profile_id}' provider '{}' does not match {kind} '{id}' provider '{provider}'",
                profile.provider
            ).into());
        }
    }
    *slot = next.map(str::to_owned);
    persist_org_document(path, &document).map_err(WriteError::Other)
}

/// Removes only an unbound catalog entry, preserving credential material in its managed home.
pub fn remove_provider_auth_profile(profile_id: &str, provider: &str) -> Result<(), WriteError> {
    unlink_at(&org_yaml_path()?, profile_id, provider)
}

pub fn remove_provider_auth_profile_at(
    org_path: &Path,
    profile_id: &str,
    provider: &str,
) -> Result<(), String> {
    unlink_at(org_path, profile_id, provider).map_err(|e| e.to_string())
}

fn unlink_at(org_path: &Path, profile_id: &str, provider: &str) -> Result<(), WriteError> {
    let _guard = ORG_PROFILE_WRITE_LOCK
        .lock()
        .map_err(|_| "org profile writer lock poisoned".to_string())?;
    let mut document = load_org_document(org_path)?;
    let Some(profile) = document.provider_auth_profiles.get(profile_id) else {
        return Err(WriteError::NotFound(format!(
            "auth profile '{profile_id}' not found"
        )));
    };
    if !profile.provider.eq_ignore_ascii_case(provider) {
        return Err(format!(
            "auth profile '{profile_id}' belongs to provider '{}', not '{provider}'",
            profile.provider
        )
        .into());
    }
    let bound_agents = document
        .agents
        .iter()
        .filter(|(_, agent)| agent.auth_profile.as_deref() == Some(profile_id))
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    let bound_channels = document
        .channels
        .as_ref()
        .into_iter()
        .flat_map(|channels| channels.by_id.iter())
        .filter(|(_, binding)| binding.auth_profile.as_deref() == Some(profile_id))
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    if !bound_agents.is_empty() || !bound_channels.is_empty() {
        return Err(WriteError::StillBound(format!(
            "auth profile '{profile_id}' is still bound to agents [{}] or channels [{}]; select default first",
            bound_agents.join(", "),
            bound_channels.join(", ")
        )));
    }
    if document
        .provider_auth_primary_profiles
        .get(provider)
        .is_some_and(|primary| primary == profile_id)
    {
        return Err(format!(
            "auth profile '{profile_id}' is the provider primary; select another primary first"
        )
        .into());
    }
    if document.provider_auth_fallbacks.values().any(|policy| {
        policy.fallback_profile.as_deref() == Some(profile_id)
            || policy.priority.iter().any(|id| id == profile_id)
    }) {
        return Err(WriteError::StillBound(format!(
            "auth profile '{profile_id}' is still bound to a fallback policy; detach it first"
        )));
    }
    document.provider_auth_profiles.remove(profile_id);
    persist_org_document(org_path, &document).map_err(WriteError::Other)
}

#[cfg(test)]
use crate::services::org_catalog::read_auth_catalog_at as read_org_schema;
#[cfg(test)]
use std::fs;

#[cfg(test)]
mod tests;

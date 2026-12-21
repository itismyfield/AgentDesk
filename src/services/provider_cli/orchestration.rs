use serde_json::json;

use super::io::{load_registry, save_migration_state, save_registry};
use super::registry::{MigrationState, ProviderChannels, ProviderCliMigrationState};
use super::session_guard::{SessionGuardEvaluation, evaluate_session_migration_guards};
use super::upgrade::{advance_to, transition};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromotePolicy {
    pub clear_all_overrides: bool,
    pub propagate_guard_errors: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PromoteMigrationError {
    Validation(String),
    AdvanceTransition(String),
    Transition(String),
    SaveState(String),
    UpdateRegistry(String),
    GuardBlocked {
        blockers: String,
        override_clear_error: Option<String>,
    },
}

pub fn promote_provider_migration(
    root: &std::path::Path,
    provider: &str,
    state: &mut ProviderCliMigrationState,
    evidence: Option<&str>,
    policy: PromotePolicy,
) -> Result<(), PromoteMigrationError> {
    use PromoteMigrationError as E;
    if state.state == MigrationState::ProviderAgentsMigrated {
        return Ok(());
    }
    let adv = |s: &mut ProviderCliMigrationState, next, ev| {
        advance_to(s, next, ev).map_err(E::AdvanceTransition)
    };
    let save = |s: &ProviderCliMigrationState| {
        save_migration_state(root, s).map_err(|e| E::SaveState(e.to_string()))
    };

    if state.state == MigrationState::CanaryActive {
        let ev = canary_promotion_evidence(root, state, evidence).map_err(E::Validation)?;
        adv(state, MigrationState::CanaryPassed, Some(ev))?;
    }
    match state.state {
        MigrationState::CanaryPassed => {
            adv(
                state,
                MigrationState::AwaitingOperatorPromote,
                evidence.map(str::to_string),
            )?;
            save(state)?;
        }
        MigrationState::AwaitingOperatorPromote => {}
        _ => {
            return Err(E::Validation(format!(
                "promotion requires canary_active, canary_passed, or awaiting_operator_promote state; current state is {:?}",
                state.state
            )));
        }
    }

    let guard = evaluate_provider_session_guard(
        root,
        provider,
        state.selected_agent_id.as_deref(),
        "candidate",
    );
    if !guard.is_clear() {
        let selected = state.selected_agent_id.clone();
        let tr = transition(state, MigrationState::Failed, Some(guard.evidence_json()));
        if policy.propagate_guard_errors {
            tr.map_err(E::Transition)?;
        }
        let clear = if policy.clear_all_overrides {
            clear_provider_channel_overrides(root, provider)
        } else {
            selected
                .as_deref()
                .map(|id| clear_canary_override(root, provider, id))
                .transpose()
                .map(|_| ())
        };
        let saved = save(state);
        if policy.propagate_guard_errors {
            saved?;
        }
        return Err(E::GuardBlocked {
            blockers: guard.blockers.join("; "),
            override_clear_error: clear.err(),
        });
    }

    adv(
        state,
        MigrationState::ProviderSessionsSafeEnding,
        Some(session_guard_evidence(evidence, &guard)),
    )?;
    adv(
        state,
        MigrationState::ProviderSessionsRecreated,
        Some(guard.evidence_json()),
    )?;
    promote_registry_candidate(root, provider).map_err(E::UpdateRegistry)?;
    adv(state, MigrationState::ProviderAgentsMigrated, None)?;
    save(state)
}

pub fn apply_canary_override(
    root: &std::path::Path,
    provider: &str,
    agent_id: &str,
) -> Result<(), String> {
    let mut registry = load_registry(root)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let channels = registry.providers.entry(provider.to_string()).or_default();
    if channels.candidate.is_none() {
        return Err(format!(
            "no candidate channel registered for provider: {provider}"
        ));
    }
    channels
        .agent_overrides
        .insert(agent_id.to_string(), "candidate".to_string());
    save_registry(root, &registry).map_err(|e| e.to_string())
}

pub fn clear_canary_override(
    root: &std::path::Path,
    provider: &str,
    agent_id: &str,
) -> Result<(), String> {
    let mut registry = load_registry(root)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    if let Some(channels) = registry.providers.get_mut(provider) {
        channels.agent_overrides.remove(agent_id);
    }
    save_registry(root, &registry).map_err(|e| e.to_string())
}

pub fn clear_provider_channel_overrides(
    root: &std::path::Path,
    provider: &str,
) -> Result<(), String> {
    let mut registry = load_registry(root)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    if let Some(channels) = registry.providers.get_mut(provider) {
        channels.agent_overrides.clear();
    }
    save_registry(root, &registry).map_err(|e| e.to_string())
}

pub fn promote_registry_candidate(root: &std::path::Path, provider: &str) -> Result<(), String> {
    let mut registry = load_registry(root)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let channels = registry.providers.entry(provider.to_string()).or_default();
    let candidate = channels
        .candidate
        .clone()
        .ok_or_else(|| format!("no candidate channel registered for provider: {provider}"))?;
    if channels.current.as_ref() != Some(&candidate) {
        channels.previous = channels
            .current
            .clone()
            .or_else(|| channels.previous.clone());
        channels.current = Some(candidate.clone());
    }
    channels.default = Some(candidate);
    channels.agent_overrides.clear();
    save_registry(root, &registry).map_err(|e| e.to_string())
}

pub fn rollback_registry_previous(root: &std::path::Path, provider: &str) -> Result<(), String> {
    let mut registry = load_registry(root)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let channels = registry
        .providers
        .entry(provider.to_string())
        .or_insert_with(ProviderChannels::default);
    if let Some(previous) = channels.previous.clone() {
        channels.current = Some(previous);
        channels.candidate = None;
    }
    channels.agent_overrides.clear();
    save_registry(root, &registry).map_err(|e| e.to_string())
}

pub fn evaluate_provider_session_guard(
    root: &std::path::Path,
    provider: &str,
    selected_agent_id: Option<&str>,
    target_channel: &str,
) -> SessionGuardEvaluation {
    let target_agent_ids = provider_target_agent_ids(provider, selected_agent_id);
    evaluate_session_migration_guards(root, provider, &target_agent_ids, target_channel)
}

pub fn session_guard_evidence(
    operator_evidence: Option<&str>,
    guard: &SessionGuardEvaluation,
) -> String {
    serde_json::to_string(&json!({
        "operator_evidence": operator_evidence,
        "session_guard": guard,
    }))
    .unwrap_or_else(|_| guard.evidence_json())
}

pub fn canary_promotion_evidence(
    root: &std::path::Path,
    state: &ProviderCliMigrationState,
    operator_evidence: Option<&str>,
) -> Result<String, String> {
    let operator_evidence = operator_evidence
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "promotion from canary_active requires --evidence describing canary verification"
                .to_string()
        })?;
    let agent_id = state
        .selected_agent_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "promotion requires a selected canary agent".to_string())?;
    let candidate = state
        .candidate_channel
        .as_ref()
        .ok_or_else(|| "promotion requires a candidate channel in migration state".to_string())?;
    let canary_launch = super::canary::verified_candidate_launch_artifact(
        root,
        &state.provider,
        agent_id,
        candidate,
        canary_active_since(state),
    )?;

    match canary_launch {
        Some(launch) => Ok(serde_json::to_string(&json!({
            "operator_evidence": operator_evidence,
            "canary_launch": launch,
        }))
        .unwrap_or_else(|_| operator_evidence.to_string())),
        None => {
            eprintln!(
                "WARNING: no candidate launch artifact recorded for {}/{} after canary activation — proceeding without canary verification (possible quota exhaustion)",
                state.provider, agent_id
            );
            Ok(serde_json::to_string(&json!({
                "operator_evidence": operator_evidence,
                "warning": "no canary turn recorded; proceeding without canary verification (possible quota exhaustion)",
            }))
            .unwrap_or_else(|_| operator_evidence.to_string()))
        }
    }
}

fn canary_active_since(state: &ProviderCliMigrationState) -> chrono::DateTime<chrono::Utc> {
    state
        .history
        .iter()
        .rev()
        .find(|entry| entry.to_state == MigrationState::CanaryActive)
        .map(|entry| entry.transitioned_at)
        .unwrap_or(state.updated_at)
}

fn provider_target_agent_ids(provider: &str, selected_agent_id: Option<&str>) -> Vec<String> {
    let mut agent_ids = configured_provider_agent_ids(provider);
    if agent_ids.is_empty() {
        if let Some(agent_id) = selected_agent_id.filter(|value| !value.trim().is_empty()) {
            agent_ids.push(agent_id.to_string());
        }
    }
    agent_ids.sort();
    agent_ids.dedup();
    agent_ids
}

fn configured_provider_agent_ids(provider: &str) -> Vec<String> {
    configured_provider_agents(provider)
        .into_iter()
        .map(|agent| agent.agent_id)
        .collect()
}

pub fn configured_provider_agents(provider: &str) -> Vec<super::AgentInfo> {
    let Some(config) = crate::config::runtime_config_optional() else {
        return Vec::new();
    };

    config
        .agents
        .iter()
        .filter(|agent| agent_supports_provider(agent, provider))
        .map(|agent| super::AgentInfo {
            agent_id: agent.id.clone(),
            provider: provider.to_string(),
            has_active_session: false,
        })
        .collect()
}

fn agent_supports_provider(agent: &crate::config::AgentDef, provider: &str) -> bool {
    if agent.provider.eq_ignore_ascii_case(provider) {
        return true;
    }

    agent.channels.iter().any(|(provider_key, channel)| {
        if let Some(channel_provider) = channel.provider() {
            return channel_provider.eq_ignore_ascii_case(provider);
        }
        provider_key.eq_ignore_ascii_case(provider) && channel.target().is_some()
    })
}

#[cfg(test)]
#[path = "orchestration_snapshot_tests.rs"]
mod snapshot_tests;

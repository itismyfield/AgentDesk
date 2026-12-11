use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::{
    Check, CheckGroup, HealthSnapshot, SecurityExposure, dcserver_log_hint, health_providers,
};
use crate::config;

pub(super) fn check_provider_bindings(cfg: &config::Config, snapshot: &HealthSnapshot) -> Check {
    let mut health_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut disconnected = Vec::new();
    if let Some(providers) = health_providers(snapshot) {
        for entry in providers {
            if let Some(name) = entry.get("name").and_then(Value::as_str) {
                *health_counts.entry(name.to_string()).or_default() += 1;
                if entry.get("connected").and_then(Value::as_bool) == Some(false) {
                    disconnected.push(name.to_string());
                }
            }
        }
    }

    let duplicate_providers: Vec<String> = health_counts
        .iter()
        .filter(|(_, count)| **count > 1)
        .map(|(name, count)| format!("{name}x{count}"))
        .collect();

    let mut bot_bound_agents = BTreeSet::new();
    let mut bot_bound_providers = BTreeSet::new();
    for bot in cfg.discord.bots.values() {
        if let Some(agent) = bot
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            bot_bound_agents.insert(agent.to_string());
        }
        if let Some(provider) = bot
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            bot_bound_providers.insert(provider.to_string());
        }
    }

    let mut bindings = Vec::new();
    let mut missing_channels = Vec::new();
    let mut missing_runtime_providers = Vec::new();
    let mut missing_auth_hints = Vec::new();
    for agent in &cfg.agents {
        let mut agent_has_channel = false;
        for (slot_provider, channel) in agent.channels.iter() {
            let Some(target) = channel.target() else {
                continue;
            };
            agent_has_channel = true;
            let provider = channel
                .provider()
                .unwrap_or_else(|| slot_provider.to_string());
            let target_kind = if channel.channel_id().is_some() {
                "id"
            } else if channel.channel_name().is_some() {
                "name"
            } else {
                "alias"
            };
            if !health_counts.contains_key(&provider) {
                missing_runtime_providers.push(format!("{}:{provider}", agent.id));
            }
            let has_auth_hint =
                bot_bound_agents.contains(&agent.id) || bot_bound_providers.contains(&provider);
            if !has_auth_hint {
                missing_auth_hints.push(format!("{}:{provider}", agent.id));
            }
            bindings.push(json!({
                "agent_id": agent.id,
                "agent_provider": agent.provider,
                "channel_provider": provider,
                "target_kind": target_kind,
                "target": target,
                "has_bot_binding": has_auth_hint
            }));
        }
        if !agent_has_channel {
            missing_channels.push(format!("{}:{}", agent.id, agent.provider));
        }
    }

    missing_runtime_providers.sort();
    missing_runtime_providers.dedup();
    missing_auth_hints.sort();
    missing_auth_hints.dedup();
    disconnected.sort();
    disconnected.dedup();

    let has_binding_issues = !disconnected.is_empty()
        || !missing_channels.is_empty()
        || !missing_runtime_providers.is_empty()
        || !missing_auth_hints.is_empty()
        || !duplicate_providers.is_empty();
    let detail = format!(
        "bindings={} duplicate_providers={} disconnected={} missing_channels={} missing_runtime_providers={} missing_auth_hints={}",
        bindings.len(),
        duplicate_providers.len(),
        disconnected.len(),
        missing_channels.len(),
        missing_runtime_providers.len(),
        missing_auth_hints.len()
    );
    let evidence = json!({
        "bindings": bindings,
        "duplicate_providers": duplicate_providers,
        "disconnected_providers": disconnected,
        "missing_channels": missing_channels,
        "missing_runtime_providers": missing_runtime_providers,
        "missing_auth_hints": missing_auth_hints,
    });

    if !has_binding_issues {
        Check::ok(
            "provider_bindings",
            CheckGroup::ProviderRuntime,
            "Provider Bindings",
            detail.clone(),
        )
        .with_subsystem("provider_binding")
        .with_expected_actual("provider/agent/channel bindings consistent", detail)
        .with_evidence(evidence)
        .with_security_exposure(SecurityExposure::OperationalMetadata)
    } else {
        Check::warn(
            "provider_bindings",
            CheckGroup::ProviderRuntime,
            "Provider Bindings",
            detail.clone(),
            "Check agent/provider/channel binding and Discord bot auth hints separately.",
        )
        .with_subsystem("provider_binding")
        .with_expected_actual("provider/agent/channel bindings consistent", detail)
        .with_evidence(evidence)
        .with_security_exposure(SecurityExposure::OperationalMetadata)
        .with_next_steps(vec![
            "agentdesk doctor --json".to_string(),
            format!("tail -n 200 {}", dcserver_log_hint()),
        ])
    }
}

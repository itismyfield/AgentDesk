use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::*;
use crate::config;
use crate::services::onboarding::{
    dependencies::{ProgramState, install_hint, program},
    provider_login_status,
};
use crate::services::provider::provider_registry;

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

    let tmpl = CheckTemplate::new(
        "provider_bindings",
        CheckGroup::ProviderRuntime,
        "Provider Bindings",
    )
    .with_subsystem("provider_binding")
    .with_evidence(evidence)
    .with_security_exposure(SecurityExposure::OperationalMetadata);

    if !has_binding_issues {
        tmpl.ok(detail.clone())
            .with_expected_actual("provider/agent/channel bindings consistent", detail)
    } else {
        tmpl.warn(
            detail.clone(),
            "Check agent/provider/channel binding and Discord bot auth hints separately.",
        )
        .with_expected_actual("provider/agent/channel bindings consistent", detail)
        .with_next_steps(vec![
            "agentdesk doctor --json".to_string(),
            format!("tail -n 200 {}", dcserver_log_hint()),
        ])
    }
}

fn health_providers(snapshot: &HealthSnapshot) -> Option<&Vec<Value>> {
    snapshot.body.as_ref()?.get("providers")?.as_array()
}

fn provider_connected(snapshot: &HealthSnapshot, provider: &ProviderKind) -> Option<bool> {
    let provider_name = provider.as_str();
    health_providers(snapshot)?
        .iter()
        .find(|entry| entry.get("name").and_then(Value::as_str) == Some(provider_name))
        .and_then(|entry| entry.get("connected").and_then(Value::as_bool))
}

fn configured_provider_names(cfg: &config::Config, snapshot: &HealthSnapshot) -> BTreeSet<String> {
    let mut configured = BTreeSet::new();
    for agent in &cfg.agents {
        if let Some(provider) = ProviderKind::from_str(&agent.provider) {
            configured.insert(provider.as_str().to_string());
        }
    }

    if let Some(providers) = health_providers(snapshot) {
        for entry in providers {
            if let Some(name) = entry.get("name").and_then(Value::as_str) {
                configured.insert(name.to_string());
            }
        }
    }

    configured
}

fn provider_runtime_guidance(provider: &ProviderKind) -> String {
    let provider_name = provider.as_str();
    let log_hint = dcserver_log_hint();
    format!(
        "Check {provider_name} CLI installation/PATH and service runtime PATH. If there are connection issues, check {log_hint} logs and provider authentication status."
    )
}

fn provider_check_id(provider: &ProviderKind) -> &'static str {
    provider.doctor_check_id()
}

pub(super) fn build_provider_checks(cfg: &config::Config, snapshot: &HealthSnapshot) -> Vec<Check> {
    let configured = configured_provider_names(cfg, snapshot);
    let mut checks = vec![runtime_checks::check_runtime_path()];
    checks.extend(provider_registry().iter().filter_map(|entry| {
        let configured = configured.contains(entry.id);
        Some(check_provider_cli(entry.kind()?, configured, snapshot))
    }));
    checks.extend([
        provider_bindings::check_provider_bindings(cfg, snapshot),
        check_claude_cswap_global_conflict(),
        check_credential_permissions(cfg),
    ]);
    checks
}

fn provider_capability_summary(provider: &ProviderKind) -> String {
    provider
        .capabilities()
        .map(|caps| {
            let mut parts = Vec::new();
            if caps.supports_structured_output {
                parts.push("structured-output");
            }
            if caps.supports_resume {
                parts.push("resume");
            }
            if caps.supports_tool_stream {
                parts.push("tool-stream");
            }
            parts.join(", ")
        })
        .unwrap_or_else(|| "unsupported".to_string())
}

fn provider_credential_summary(probe: &ProviderRuntimeProbe) -> String {
    match (probe.credential_present, probe.credential_source.as_deref()) {
        (true, Some(source)) => {
            format!("credentials=present source={source} (auth usability unverified)")
        }
        (true, None) => {
            "credentials=present source=unknown (auth usability unverified)".to_string()
        }
        (false, _) => "credentials=not_observed (auth usability unverified)".to_string(),
    }
}

fn provider_auth_check_command(provider: &ProviderKind, binary_name: &str) -> String {
    crate::services::provider::provider_login_args(provider)
        .map(|args| format!("{binary_name} {}", args.join(" ")))
        .unwrap_or_else(|| crate::services::provider_auth::auth_check_hint(None, binary_name))
}

fn provider_runtime_evidence(probe: &ProviderRuntimeProbe) -> Value {
    json!({
        "provider": probe.provider.as_str(),
        "credential_present": probe.credential_present,
        "credential_source": probe.credential_source.clone(),
        "credential_status_basis": "presence_only",
        "auth_usability_verified": false,
        "auth_check_argv": crate::services::provider::provider_login_args(&probe.provider).map(|args| format!("{} {}", probe.capabilities.binary_name, args.join(" "))),
        "binary_source": probe.resolution.source.clone(),
        "resolved_path": probe.resolution.resolved_path.clone(),
        "canonical_path": probe.resolution.canonical_path.clone(),
        "probe_failure_kind": probe.probe_failure_kind.clone(),
        "resolution_failure_kind": probe.resolution.failure_kind.clone(),
        "resolution_attempts": probe.resolution.attempts.clone(),
        "skipped_candidate_failures": probe.skipped_candidate_failures.clone(),
    })
}

fn check_provider_cli(
    provider: ProviderKind,
    configured: bool,
    snapshot: &HealthSnapshot,
) -> Check {
    let id = provider_check_id(&provider);
    let name = provider_cli_check_name(&provider);
    let capability_summary = provider_capability_summary(&provider);
    let connected = provider_connected(snapshot, &provider);
    let log_hint = dcserver_log_hint();
    let base = CheckTemplate::new(id, CheckGroup::ProviderRuntime, name);
    match provider.probe_runtime() {
        Some(probe) => {
            let binary_name = probe.capabilities.binary_name;

            let login = if probe.resolution.resolved_path.is_none() {
                ProgramState::Missing
            } else if probe.version.is_none() {
                ProgramState::Unavailable
            } else {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok()
                    .map(|runtime| {
                        runtime.block_on(provider_login_status(&provider, &probe.resolution))
                    })
                    .unwrap_or(ProgramState::Unavailable)
            };
            let mut evidence = provider_runtime_evidence(&probe);
            evidence["login_status"] = json!(login);
            let probed = base
                .with_evidence(evidence)
                .with_security_exposure(SecurityExposure::CredentialMetadata);
            match (
                probe.resolution.resolved_path.clone(),
                probe.version.clone(),
            ) {
                (Some(path), Some(ver)) => {
                    let health_note = match connected {
                        Some(true) => "health=connected".to_string(),
                        Some(false) => "health=disconnected".to_string(),
                        None => "health=unknown".to_string(),
                    };
                    let source = probe
                        .resolution
                        .source
                        .as_deref()
                        .unwrap_or("unknown_source");
                    let auth_note =
                        format!("{}; login={login:?}", provider_credential_summary(&probe));
                    let detail = format!(
                        "{ver} — {path} [{source}; {capability_summary}; {health_note}; {auth_note}]"
                    );
                    let tmpl = probed.with_path(path);

                    if !configured {
                        tmpl.ok(format!(
                            "{detail} — installed but not referenced by current config/health"
                        ))
                        .with_expected_actual(
                            "provider configured only when used",
                            "binary exists but provider is unused",
                        )
                    } else if login != ProgramState::Ready {
                        tmpl.warn(detail, provider_runtime_guidance(&provider))
                            .with_expected_actual("provider CLI login ready", format!("{login:?}"))
                            .with_next_steps(vec![
                                program(provider.as_str())
                                    .and_then(|row| row.manual)
                                    .unwrap_or("로그인 상태를 확인하세요.")
                                    .to_owned(),
                                provider_auth_check_command(&provider, binary_name),
                                format!("which {}", binary_name),
                                format!("tail -n 200 {}", log_hint),
                            ])
                    } else if connected == Some(false) {
                        tmpl.warn(detail, provider_runtime_guidance(&provider))
                            .with_expected_actual("provider connected", "provider disconnected")
                            .with_next_steps(vec![
                                format!("which {}", binary_name),
                                format!("tail -n 200 {}", log_hint),
                            ])
                    } else {
                        tmpl.ok(detail).with_expected_actual(
                            "provider binary usable",
                            "provider binary usable",
                        )
                    }
                }
                (Some(path), None) => {
                    let source = probe
                        .resolution
                        .source
                        .as_deref()
                        .unwrap_or("unknown_source");
                    let probe_failure_kind = probe
                        .probe_failure_kind
                        .clone()
                        .unwrap_or_else(|| "version_probe_failed".to_string());
                    let detail = format!(
                        "{path} — version probe failed [{source}; {probe_failure_kind}; {capability_summary}; {}]",
                        provider_credential_summary(&probe)
                    );
                    let tmpl = probed.with_path(path);
                    if configured {
                        tmpl.fail(detail, provider_runtime_guidance(&provider))
                            .with_expected_actual(
                                "provider version probe succeeds",
                                "version probe failed",
                            )
                            .with_next_steps(vec![
                                format!("which {}", binary_name),
                                format!("tail -n 200 {}", log_hint),
                            ])
                    } else {
                        tmpl.ok(detail).with_expected_actual(
                            "provider probe required only when configured",
                            "version probe failed for unused provider",
                        )
                    }
                }
                (None, Some(ver)) => probed
                    .ok(format!(
                        "{ver} — unknown path [{capability_summary}; {}]",
                        provider_credential_summary(&probe)
                    ))
                    .with_expected_actual("provider path known", "version known but path unknown"),
                (None, None) => {
                    let failure_kind = probe
                        .resolution
                        .failure_kind
                        .clone()
                        .unwrap_or_else(|| "not_found".to_string());
                    if configured {
                        probed
                            .fail(
                                format!(
                                    "not found in runtime PATH [{failure_kind}; {capability_summary}; {}]",
                                    provider_credential_summary(&probe)
                                ),
                                provider_runtime_guidance(&provider),
                            )
                            .with_expected_actual(
                                "provider binary exists in runtime PATH",
                                "provider binary not found in runtime PATH",
                            )
                            .with_next_steps(vec![
                                program(provider.as_str()).map(|row| install_hint(row.install)).unwrap_or("설치 확인").to_owned(),
                                "echo $PATH".to_string(),
                                format!("which {}", binary_name),
                                format!("tail -n 200 {}", log_hint),
                            ])
                    } else {
                        probed
                            .ok(format!(
                                "not configured [{capability_summary}; {}]",
                                provider_credential_summary(&probe)
                            ))
                            .with_expected_actual(
                                "provider configured if needed",
                                "provider not configured",
                            )
                    }
                }
            }
        }
        None => base
            .fail("unsupported provider", "Unsupported provider.")
            .with_expected_actual("supported provider", "unsupported provider"),
    }
}

#[derive(Debug)]
struct PermissionFinding {
    label: &'static str,
    path: String,
    exists: bool,
    mode: Option<String>,
    owner_is_current: Option<bool>,
    risk: Option<String>,
}

fn permission_finding(label: &'static str, path: &Path, _sensitive: bool) -> PermissionFinding {
    let metadata = fs::metadata(path);
    let Ok(_metadata) = metadata else {
        return PermissionFinding {
            label,
            path: path.display().to_string(),
            exists: false,
            mode: None,
            owner_is_current: None,
            risk: None,
        };
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = _metadata.mode() & 0o777;
        let owner_is_current = _metadata.uid() == unsafe { libc::geteuid() };
        let risk = if _sensitive && mode & 0o077 != 0 {
            Some(format!("mode {mode:o} exposes group/other bits"))
        } else if !owner_is_current {
            Some("owner differs from current user".to_string())
        } else {
            None
        };
        PermissionFinding {
            label,
            path: path.display().to_string(),
            exists: true,
            mode: Some(format!("{mode:o}")),
            owner_is_current: Some(owner_is_current),
            risk,
        }
    }

    #[cfg(not(unix))]
    {
        PermissionFinding {
            label,
            path: path.display().to_string(),
            exists: true,
            mode: None,
            owner_is_current: None,
            risk: None,
        }
    }
}

pub(super) fn check_claude_cswap_global_conflict() -> Check {
    let catalog = crate::services::provider_auth_profile::queries::provider_auth_catalog();
    let named = crate::services::provider_auth_profile::named_claude_profile_ids(&catalog);
    let tmpl = CheckTemplate::new(
        "claude_cswap_global_conflict",
        CheckGroup::ProviderRuntime,
        "Claude cswap vs named profiles",
    );
    if named.is_empty() {
        return tmpl.ok("No named Claude auth profiles; cswap remains the default/global switch.");
    }
    tmpl.warn(
        format!(
            "Named Claude profiles present ({}). cswap switch stays machine-global for the default home.",
            named.join(", ")
        ),
        "Keep /api/claude-accounts for the default Claude login only. Extra Claude accounts use isolated CLAUDE_CONFIG_DIR homes and must not be switched via cswap.",
    )
    .with_next_steps(vec![
        "Use Settings → Providers extra Claude accounts instead of cswap for named profiles."
            .to_string(),
    ])
    .with_evidence(json!({ "named_claude_profiles": named }))
}

pub(super) fn check_credential_permissions(cfg: &config::Config) -> Check {
    let mut candidates: Vec<(&'static str, PathBuf, bool)> = Vec::new();
    if let Some(root) = config::runtime_root() {
        candidates.push((
            "agentdesk_yaml",
            crate::config::config_path::config_path_in(&root),
            cfg.server
                .auth_token
                .as_deref()
                .is_some_and(|token| !token.trim().is_empty()),
        ));
        candidates.push((
            "discord_credential_dir",
            crate::runtime_layout::credential_dir(&root),
            true,
        ));
        let mut bots = cfg.discord.bots.keys().collect::<Vec<_>>();
        bots.sort_unstable();
        for bot_name in bots {
            let label = match bot_name.as_str() {
                "provider" | "provider_2" => "discord_provider_token",
                "command" => "discord_command_token",
                "notify" => "discord_notify_token",
                _ => "discord_bot_token",
            };
            candidates.push((
                label,
                crate::runtime_layout::credential_token_path(&root, bot_name),
                true,
            ));
        }
    }
    let findings = candidates
        .iter()
        .map(|(label, path, sensitive)| permission_finding(label, path, *sensitive))
        .collect::<Vec<_>>();
    let risks = findings
        .iter()
        .filter_map(|finding| {
            finding
                .risk
                .as_ref()
                .map(|risk| format!("{}: {risk}", finding.label))
        })
        .collect::<Vec<_>>();
    let existing = findings.iter().filter(|finding| finding.exists).count();
    let evidence = json!({
        "checked": findings.iter().map(|finding| json!({
            "label": finding.label,
            "path": finding.path.clone(),
            "exists": finding.exists,
            "mode": finding.mode.clone(),
            "owner_is_current": finding.owner_is_current,
            "risk": finding.risk.clone(),
        })).collect::<Vec<_>>(),
        "risk_count": risks.len(),
    });
    let detail = format!(
        "checked={} existing={} risks={}",
        findings.len(),
        existing,
        risks.len()
    );
    let tmpl = CheckTemplate::new(
        "credential_permissions",
        CheckGroup::ProviderRuntime,
        "Credential Permissions",
    )
    .with_subsystem("security")
    .with_evidence(evidence)
    .with_security_exposure(SecurityExposure::CredentialMetadata);
    if risks.is_empty() {
        tmpl.ok(detail.clone())
            .with_expected_actual("no credential permission risks", detail)
    } else {
        tmpl.warn(
            format!("{detail}; {}", risks.join("; ")),
            "credential/config 파일 내용은 읽거나 출력하지 않고 권한/owner metadata만 점검했습니다.",
        )
        .with_expected_actual("credential files owned by current user with private permissions", detail)
        .with_next_steps(vec![
            "chmod 700 ~/.adk/release/credential".to_string(),
            "chmod 600 <credential-file>".to_string(),
        ])
    }
}

fn provider_cli_check_name(provider: &ProviderKind) -> &'static str {
    match provider {
        ProviderKind::Claude => "claude CLI",
        ProviderKind::Codex => "codex CLI",
        ProviderKind::Antigravity => "agy CLI",
        ProviderKind::Unsupported(_) => "provider CLI",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_catalog_warns_without_a_primary_profile() {
        let runtime = crate::config::TestRuntimeRootGuard::new();
        let home = tempfile::tempdir().unwrap();
        let home_path = std::fs::canonicalize(home.path()).unwrap();
        let home_guard =
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home_path);
        let profile_home = home_path.join(".adk/profiles/claude/work");
        std::fs::create_dir_all(&profile_home).unwrap();
        let org = crate::runtime_layout::org_schema_path(&crate::config::runtime_root().unwrap());
        std::fs::create_dir_all(org.parent().unwrap()).unwrap();
        let schema = json!({
            "version": 1,
            "agents": {},
            "provider_auth_profiles": {"work": {"provider": "claude", "home": profile_home}},
            "provider_auth_primary_profiles": {},
        });
        std::fs::write(org, serde_yaml::to_string(&schema).unwrap()).unwrap();
        let check = check_claude_cswap_global_conflict();
        assert_eq!(check.status, CheckStatus::Warn);
        assert_eq!(
            check.evidence.unwrap()["named_claude_profiles"],
            json!(["work"])
        );
        drop(home_guard);
        drop(runtime);
    }

    #[cfg(unix)]
    #[test]
    fn configured_agy_cli_is_checked_without_a_credential_warning() {
        use std::os::unix::fs::PermissionsExt;

        let _runtime = crate::config::TestRuntimeRootGuard::new();
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("agy");
        std::fs::write(&cli, "#!/bin/sh\necho 1.6.4\n").unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _cli = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_AGY_PATH",
            &cli,
        );
        let snapshot = HealthSnapshot {
            base: "injected".into(),
            body: Some(json!({"providers": [{"name": "antigravity", "connected": true}]})),
            error: None,
        };
        let checks = build_provider_checks(&config::Config::default(), &snapshot);
        let agy = checks
            .iter()
            .find(|check| check.id == "provider_antigravity")
            .expect("doctor reports the agy CLI");
        assert_eq!(agy.status, CheckStatus::Pass, "{}", agy.detail);
        assert!(agy.detail.contains("1.6.4"), "{}", agy.detail);
    }
}

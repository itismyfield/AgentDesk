use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use serde_json::json;

use crate::services::provider_cli::orchestration::{
    PromoteMigrationError, PromotePolicy, apply_canary_override, clear_canary_override,
    configured_provider_agents, promote_provider_migration, rollback_registry_previous,
};
use crate::services::provider_cli::registry::{
    MigrationState, PROVIDER_UPDATE_STRATEGIES, ProviderCliChannel, ProviderCliMigrationState,
    ProviderCliRegistry, load_migration_state, load_registry, save_migration_state, save_registry,
    save_smoke_result,
};
use crate::services::provider_cli::smoke::run_smoke;
use crate::services::provider_cli::snapshot::snapshot_current_channel;
use crate::services::provider_cli::upgrade::{
    self, migration_state_rank, new_migration_state, run_upgrade, transition,
};
use crate::services::provider_cli::{
    build_retention_set, cleanup_dry_run, migration_state_wire_value,
};

const SUPPORTED_PROVIDERS: &[&str] = &["codex", "claude"];

#[derive(Args)]
pub struct ProviderCliArgs {
    #[command(subcommand)]
    pub action: ProviderCliAction,
}

#[derive(Subcommand)]
pub enum ProviderCliAction {
    /// Show current registry channels and migration states
    Status {
        /// Restrict output to a single provider (codex, claude)
        provider: Option<String>,
        /// Output raw JSON instead of the default table
        #[arg(long)]
        json: bool,
    },
    /// Show what a migration would do without running it
    Plan {
        /// Provider to plan (codex, claude)
        provider: String,
    },
    /// [step] Snapshot current binary and run upgrade
    ///
    /// Use `agentdesk provider-cli run` for the full automated migration.
    Upgrade {
        /// Provider to upgrade
        provider: String,
        /// Skip preserving the previous binary (for mutates_in_place providers)
        #[arg(long)]
        skip_previous_preservation: bool,
        /// Override candidate binary path after upgrade
        #[arg(long)]
        candidate_path: Option<String>,
    },
    /// [step] Run smoke checks against current or candidate binary
    ///
    /// Smoke is run automatically by `agentdesk provider-cli run`.
    Smoke {
        /// Provider to smoke-test
        provider: String,
        /// Channel to test: current or candidate
        #[arg(long, default_value = "current")]
        channel: String,
    },
    /// [step] Select a canary agent for the migration
    ///
    /// Canary selection is handled automatically by `agentdesk provider-cli run`.
    Canary {
        /// Provider to select canary for
        provider: String,
        /// Explicitly request this agent as the canary
        #[arg(long = "agent")]
        canary_agent: Option<String>,
    },
    /// Confirm promotion after canary passes (operator gate)
    Promote {
        /// Provider to promote
        provider: String,
        /// Operator note recorded in migration history
        #[arg(long)]
        evidence: Option<String>,
    },
    /// Roll back migration to previous state
    Rollback {
        /// Provider to roll back
        provider: String,
        /// Operator note recorded in migration history
        #[arg(long)]
        evidence: Option<String>,
    },
    /// List paths eligible for cleanup (dry-run only — deletion not implemented)
    Cleanup {
        /// Provider to inspect
        provider: String,
    },
    /// Run full migration orchestration up to CanaryActive
    Run {
        /// Provider to migrate
        provider: String,
        /// Override candidate path (skip upgrade step)
        #[arg(long)]
        candidate_path: Option<String>,
        /// Request a specific canary agent
        #[arg(long = "canary-agent")]
        canary_agent: Option<String>,
        /// Skip binary preservation (use with caution)
        #[arg(long)]
        skip_upgrade: bool,
        /// Skip operator confirmation gate after canary passes
        #[arg(long, alias = "auto-promote")]
        skip_confirm: bool,
    },
    /// Resume migration from the current persisted state
    Resume {
        /// Provider to resume
        provider: String,
        /// Skip operator confirmation gate after canary passes
        #[arg(long, alias = "auto-promote")]
        skip_confirm: bool,
    },
}

fn runtime_root() -> Result<PathBuf, String> {
    crate::config::runtime_root().ok_or_else(|| "AGENTDESK_ROOT_DIR not configured".to_string())
}

fn print_json(value: &serde_json::Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string())
    );
}

fn normalize_provider_arg(provider: &str) -> Result<String, String> {
    let provider = provider.trim().to_ascii_lowercase();
    if SUPPORTED_PROVIDERS.contains(&provider.as_str()) {
        Ok(provider)
    } else {
        Err(format!("unsupported provider: {provider}"))
    }
}

fn load_registry_or_default(root: &Path) -> Result<ProviderCliRegistry, String> {
    Ok(load_registry(root)
        .map_err(|e| format!("load registry: {e}"))?
        .unwrap_or_default())
}

fn load_state(root: &Path, provider: &str) -> Result<Option<ProviderCliMigrationState>, String> {
    load_migration_state(root, provider).map_err(|e| e.to_string())
}

fn require_state(root: &Path, provider: &str) -> Result<ProviderCliMigrationState, String> {
    load_state(root, provider)?
        .ok_or_else(|| format!("no migration state for provider: {provider}. Run `agentdesk provider-cli run {provider}` first."))
}

fn save_state(root: &Path, state: &ProviderCliMigrationState) -> Result<(), String> {
    save_migration_state(root, state).map_err(|e| e.to_string())
}

pub fn cmd_provider_cli(args: ProviderCliArgs) -> Result<(), String> {
    use ProviderCliAction as A;
    let mut action = args.action;
    let provider = match &mut action {
        A::Status { provider, .. } => provider.as_mut(),
        A::Plan { provider }
        | A::Upgrade { provider, .. }
        | A::Smoke { provider, .. }
        | A::Canary { provider, .. }
        | A::Promote { provider, .. }
        | A::Rollback { provider, .. }
        | A::Cleanup { provider }
        | A::Run { provider, .. }
        | A::Resume { provider, .. } => Some(provider),
    };
    if let Some(provider) = provider {
        *provider = normalize_provider_arg(provider)?;
    }
    match action {
        // --json explicit flag, or non-TTY stdout (piped/scripted) → JSON output.
        A::Status { provider, json } => cmd_status(
            provider.as_deref(),
            json || !std::io::IsTerminal::is_terminal(&std::io::stdout()),
        ),
        A::Plan { provider } => cmd_plan(&provider),
        A::Upgrade {
            provider,
            skip_previous_preservation,
            candidate_path,
        } => cmd_upgrade(
            &provider,
            skip_previous_preservation,
            candidate_path.as_deref(),
        ),
        A::Smoke { provider, channel } => cmd_smoke(&provider, &channel),
        A::Canary {
            provider,
            canary_agent,
        } => cmd_canary(&provider, canary_agent.as_deref()),
        A::Promote { provider, evidence } => cmd_promote(&provider, evidence.as_deref()),
        A::Rollback { provider, evidence } => cmd_rollback(&provider, evidence.as_deref()),
        A::Cleanup { provider } => cmd_cleanup(&provider),
        A::Run {
            provider,
            candidate_path,
            canary_agent,
            skip_upgrade,
            skip_confirm,
        } => cmd_run(
            &provider,
            candidate_path.as_deref(),
            canary_agent.as_deref(),
            skip_upgrade,
            skip_confirm,
        ),
        A::Resume {
            provider,
            skip_confirm,
        } => cmd_resume(&provider, skip_confirm),
    }
}

fn cmd_status(provider: Option<&str>, json_output: bool) -> Result<(), String> {
    let root = runtime_root()?;
    let registry = load_registry_or_default(&root)?;

    let filter: Vec<&str> = if let Some(p) = provider {
        vec![p]
    } else {
        SUPPORTED_PROVIDERS.to_vec()
    };

    let status_rows: Vec<_> = filter
        .into_iter()
        .map(|p| {
            let ch = registry.providers.get(p);
            let cur = ch
                .and_then(|c| c.current.clone())
                .or_else(|| snapshot_current_channel(p))
                .map(|c| c.version);
            let mig = load_migration_state(&root, p).ok().flatten();
            (
                p,
                cur,
                ch.and_then(|c| c.candidate.as_ref()).map(|c| &c.version),
                ch.and_then(|c| c.previous.as_ref()).map(|c| &c.version),
                mig.as_ref().map(|m| format!("{:?}", m.state)),
                mig.and_then(|m| m.selected_agent_id),
            )
        })
        .collect();

    if json_output {
        let output: Vec<_> = status_rows
            .iter()
            .map(|(p, cur, cand, prev, state, canary)| {
                json!({
                    "provider": p, "current": cur, "candidate": cand,
                    "previous": prev, "migration_state": state, "canary_agent": canary,
                })
            })
            .collect();
        print_json(&json!({ "providers": output }));
        return Ok(());
    }

    let d = |v: Option<&str>| v.unwrap_or("-").to_string();
    let rows: Vec<[String; 5]> = status_rows
        .iter()
        .map(|(p, cur, cand, _, state, canary)| {
            [
                (*p).to_string(),
                d(cur.as_deref()),
                d(cand.map(String::as_str)),
                d(state.as_deref()),
                d(canary.as_deref()),
            ]
        })
        .collect();

    const HEADERS: [&str; 5] = ["PROVIDER", "CURRENT", "CANDIDATE", "STATE", "CANARY AGENT"];
    let mut col_widths: [usize; 5] = HEADERS.map(|h| h.len());
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            col_widths[i] = col_widths[i].max(cell.len());
        }
    }

    let fmt_row = |cells: &[String]| -> String {
        cells
            .iter()
            .zip(col_widths.iter())
            .map(|(cell, &w)| format!("{cell:<w$}"))
            .collect::<Vec<_>>()
            .join("  ")
    };

    let header_strs: Vec<String> = HEADERS.iter().map(|s| s.to_string()).collect();
    println!("{}", fmt_row(&header_strs));
    println!(
        "{}",
        col_widths
            .iter()
            .map(|&w| "-".repeat(w))
            .collect::<Vec<_>>()
            .join("  ")
    );
    for row in &rows {
        println!("{}", fmt_row(row));
    }

    Ok(())
}

fn cmd_plan(provider: &str) -> Result<(), String> {
    let strategy = PROVIDER_UPDATE_STRATEGIES
        .iter()
        .find(|s| s.provider == provider)
        .ok_or_else(|| format!("no update strategy for provider: {provider}"))?;

    let snapshot = snapshot_current_channel(provider);

    print_json(&json!({
        "provider": provider,
        "strategy": {
            "install_source": strategy.install_source,
            "command": strategy.command_argv,
            "mutates_in_place": strategy.mutates_in_place,
            "allow_candidate_path_change": strategy.allow_candidate_path_change,
        },
        "current_version": snapshot.as_ref().map(|ch| &ch.version),
        "current_path": snapshot.as_ref().map(|ch| &ch.canonical_path),
        "plan": [
            "1. snapshot current binary",
            "2. preserve previous binary (mutates_in_place)",
            "3. run upgrade command",
            "4. smoke check candidate",
            "5. select canary agent",
            "6. start canary session",
            "7. await canary pass",
            "8. await operator confirm_promote",
            "9. recreate all provider sessions",
        ],
    }));
    Ok(())
}

fn cmd_upgrade(
    provider: &str,
    skip_previous_preservation: bool,
    candidate_path: Option<&str>,
) -> Result<(), String> {
    let root = runtime_root()?;

    let current = snapshot_current_channel(provider)
        .ok_or_else(|| format!("cannot resolve current binary for provider: {provider}"))?;

    eprintln!("Current {provider} version: {}", current.version);

    let (candidate, output) = if let Some(path) = candidate_path {
        let candidate = build_manual_candidate_channel(provider, path);
        let output = json!({
            "provider": provider,
            "candidate_path": candidate.canonical_path,
            "note": "manual candidate override — upgrade command was skipped",
        });
        (candidate, output)
    } else {
        let prev_path = previous_binary_path(&root, provider);
        let result = run_upgrade(
            provider,
            &current,
            Some(prev_path.as_path()),
            skip_previous_preservation,
        )
        .map_err(|e| format!("upgrade failed: {e}"))?;
        eprintln!(
            "Upgraded {provider}: {} -> {}",
            result.pre_version, result.post_version
        );
        let output = json!({
            "provider": provider,
            "pre_version": result.pre_version,
            "post_version": result.post_version,
            "candidate_path": result.candidate_channel.canonical_path,
        });
        (result.candidate_channel, output)
    };
    let mut state = load_state(&root, provider)?
        .unwrap_or_else(|| new_migration_state(provider, current.clone()));
    state.candidate_channel = Some(candidate.clone());
    save_state(&root, &state)?;
    let mut registry = load_registry_or_default(&root)?;
    let channels = registry.providers.entry(provider.to_string()).or_default();
    channels.current.get_or_insert(current);
    channels.candidate = Some(candidate);
    save_registry(&root, &registry).map_err(|e| e.to_string())?;
    print_json(&output);
    Ok(())
}

fn previous_binary_path(root: &Path, provider: &str) -> PathBuf {
    root.join("runtime")
        .join(format!("{provider}-previous-binary"))
}

fn build_manual_candidate_channel(provider: &str, path: &str) -> ProviderCliChannel {
    let channel = snapshot_current_channel(provider);
    ProviderCliChannel {
        path: path.to_string(),
        canonical_path: std::fs::canonicalize(path)
            .map_or_else(|_| path.to_string(), |p| p.to_string_lossy().to_string()),
        source: "manual_override".to_string(),
        ..channel.unwrap_or_else(|| ProviderCliChannel {
            path: String::new(),
            canonical_path: String::new(),
            version: "unknown".to_string(),
            version_output: None,
            source: String::new(),
            checked_at: chrono::Utc::now(),
            evidence: Default::default(),
        })
    }
}

fn cmd_smoke(provider: &str, channel: &str) -> Result<(), String> {
    let root = runtime_root()?;
    let registry = load_registry_or_default(&root)?;

    let ch_info = registry
        .providers
        .get(provider)
        .and_then(|channels| match channel {
            "current" => channels.current.as_ref(),
            "candidate" => channels.candidate.as_ref(),
            "previous" => channels.previous.as_ref(),
            _ => None,
        })
        .ok_or_else(|| format!("no {channel} channel for provider: {provider}"))?;

    let result = run_smoke(provider, channel, &ch_info.path, &ch_info.canonical_path);
    let passed = crate::services::provider_cli::smoke::smoke_passed(&result);

    save_smoke_result(&root, &result).map_err(|e| e.to_string())?;

    print_json(&json!({
        "provider": provider,
        "channel": channel,
        "overall_status": result.overall_status,
        "passed": passed,
        "version_check": format!("{:?}", result.checks.version),
    }));

    if !passed {
        return Err(format!("smoke check failed for {provider}/{channel}"));
    }
    Ok(())
}

fn cmd_canary(provider: &str, canary_agent: Option<&str>) -> Result<(), String> {
    let root = runtime_root()?;

    let mut state = require_state(&root, provider)?;

    if !canary_override_allowed(&state.state) {
        return Err(format!(
            "canary override requires smoke_candidate_passed or canary_selected state; current state is {:?}",
            state.state
        ));
    }

    let agent_id = [canary_agent, state.selected_agent_id.as_deref()]
        .into_iter()
        .flatten()
        .find(|agent| !agent.trim().is_empty())
        .map(str::to_string)
        .ok_or("no canary agent specified (use --agent <agent-id>)")?;

    state.selected_agent_id = Some(agent_id.clone());
    if state.state == MigrationState::SmokeCandidatePassed {
        transition(&mut state, MigrationState::CanarySelected, None)
            .map_err(|e| format!("transition error: {e}"))?;
    }
    save_state(&root, &state)?;
    apply_canary_override(&root, provider, &agent_id)?;

    print_json(&json!({
        "provider": provider,
        "canary_agent_id": agent_id,
    }));
    Ok(())
}

fn canary_override_allowed(state: &MigrationState) -> bool {
    matches!(
        state,
        MigrationState::SmokeCandidatePassed | MigrationState::CanarySelected
    )
}

fn cmd_promote(provider: &str, evidence: Option<&str>) -> Result<(), String> {
    let root = runtime_root()?;
    let mut state = require_state(&root, provider)?;

    promote_provider_migration(
        &root,
        provider,
        &mut state,
        evidence,
        PromotePolicy {
            clear_all_overrides: false,
            propagate_guard_errors: true,
        },
    )
    .map_err(|error| {
        use PromoteMigrationError as E;
        match error {
            E::Validation(m) | E::SaveState(m) | E::UpdateRegistry(m) => m,
            E::AdvanceTransition(e) => format!("transition error: advance_to: {e}"),
            E::Transition(e) => format!("transition error: {e}"),
            E::GuardBlocked {
                blockers,
                override_clear_error: Some(e),
            } => format!(
                "safe session guard blocked promotion: {blockers}; additionally failed to clear canary override: {e}"
            ),
            E::GuardBlocked {
                blockers,
                override_clear_error: None,
            } => format!("safe session guard blocked promotion: {blockers}"),
        }
    })?;

    print_json(&json!({
        "provider": provider,
        "state": format!("{:?}", state.state),
    }));
    Ok(())
}

fn cmd_rollback(provider: &str, evidence: Option<&str>) -> Result<(), String> {
    let root = runtime_root()?;
    let mut state = require_state(&root, provider)?;

    transition(
        &mut state,
        MigrationState::RolledBack,
        evidence.map(str::to_string),
    )
    .map_err(|e| format!("transition error: {e}"))?;

    // Restore previous binary to current slot in registry if rollback_target is set.
    if state.rollback_target.is_some() || state.current_channel.is_some() {
        rollback_registry_previous(&root, provider)?;
    }

    save_state(&root, &state)?;

    print_json(&json!({
        "provider": provider,
        "state": format!("{:?}", state.state),
    }));
    Ok(())
}

fn cmd_cleanup(provider: &str) -> Result<(), String> {
    let root = runtime_root()?;
    let registry = load_registry_or_default(&root)?;

    let migration_states: Vec<_> = SUPPORTED_PROVIDERS
        .iter()
        .filter_map(|p| load_migration_state(&root, p).ok().flatten())
        .collect();

    let retention = build_retention_set(&registry, &migration_states);

    let scan_dir = root.join("runtime").join("provider-cli-binaries");
    if !scan_dir.exists() {
        print_json(&json!({ "provider": provider, "scan_dir": scan_dir, "candidates": [] }));
        return Ok(());
    }

    let candidates =
        cleanup_dry_run(&scan_dir, &retention).map_err(|e| format!("cleanup scan: {e}"))?;

    print_json(&json!({
        "provider": provider,
        "scan_dir": scan_dir,
        "candidates": candidates,
        "note": "dry-run only — no files deleted",
    }));
    Ok(())
}

fn resolve_canary_agent_id(
    provider: &str,
    requested_agent: Option<&str>,
    existing_agent: Option<&str>,
) -> Result<String, String> {
    let chosen = [requested_agent, existing_agent].into_iter().flatten();
    if let Some(agent) = chosen.into_iter().find(|agent| !agent.trim().is_empty()) {
        return Ok(agent.to_string());
    }
    let agents = configured_provider_agents(provider);
    crate::services::provider_cli::select_canary_agent(provider, &agents, None).ok_or_else(|| {
        format!("no configured canary agent found for provider: {provider}; pass --canary-agent")
    })
}

fn preserved_previous_channel(
    current: &ProviderCliChannel,
    prev_path: &std::path::Path,
) -> ProviderCliChannel {
    let path = prev_path.to_string_lossy().to_string();
    let mut evidence = current.evidence.clone();
    evidence.insert("preserved_from".to_string(), current.canonical_path.clone());
    ProviderCliChannel {
        path: path.clone(),
        canonical_path: path,
        version: current.version.clone(),
        version_output: current.version_output.clone(),
        source: "previous_preserved".to_string(),
        checked_at: chrono::Utc::now(),
        evidence,
    }
}

fn should_reuse_migration_state(state: &ProviderCliMigrationState) -> bool {
    !matches!(
        state.state,
        MigrationState::Failed
            | MigrationState::RolledBack
            | MigrationState::ProviderAgentsMigrated
    )
}

/// Full migration orchestration: runs through the state machine up to
/// `CanaryActive`. Promotion verifies a recorded candidate canary launch when
/// present, or records a warning when no launch artifact exists.
fn cmd_run(
    provider: &str,
    candidate_path: Option<&str>,
    canary_agent: Option<&str>,
    skip_upgrade: bool,
    skip_confirm: bool,
) -> Result<(), String> {
    let root = runtime_root()?;

    // Step 1: snapshot current.
    let current = snapshot_current_channel(provider)
        .ok_or_else(|| format!("cannot resolve current binary for provider: {provider}"))?;
    eprintln!("[1/7] Current {provider} version: {}", current.version);

    // Initialize or reload migration state.
    let mut state = load_state(&root, provider)?
        .filter(should_reuse_migration_state)
        .unwrap_or_else(|| new_migration_state(provider, current.clone()));

    advance_to(&mut state, MigrationState::CurrentSnapshotted, None)?;
    save_state(&root, &state)?;

    // Step 2: smoke current.
    let smoke_cur = run_smoke(provider, "current", &current.path, &current.canonical_path);
    let _ = save_smoke_result(&root, &smoke_cur);
    if !crate::services::provider_cli::smoke::smoke_passed(&smoke_cur) {
        return Err(format!("smoke check failed on current {provider} binary"));
    }
    advance_to(&mut state, MigrationState::SmokeCurrentPassed, None)?;
    save_state(&root, &state)?;
    eprintln!("[2/7] Smoke check on current binary passed");

    // Step 3: preserve previous + upgrade (unless skip_upgrade or candidate_path provided).
    let mut registry_current = current.clone();
    let mut registry_previous = current.clone();
    let skipped = match (candidate_path, skip_upgrade) {
        (Some(_), _) => Some("skipped: candidate_path provided"),
        (None, true) => Some("skipped: --skip-upgrade"),
        (None, false) => None,
    };
    advance_to(
        &mut state,
        MigrationState::PreviousPreserved,
        skipped.map(str::to_string),
    )?;
    advance_to(&mut state, MigrationState::UpgradePlanned, None)?;
    let candidate = if let Some(path) = candidate_path {
        build_manual_candidate_channel(provider, path)
    } else if skip_upgrade {
        current.clone()
    } else {
        let prev_path = previous_binary_path(&root, provider);
        let result = run_upgrade(provider, &current, Some(prev_path.as_path()), false)
            .map_err(|e| format!("upgrade: {e}"))?;
        eprintln!(
            "[3/7] Upgraded: {} -> {}",
            result.pre_version, result.post_version
        );
        registry_current = preserved_previous_channel(&current, &prev_path);
        registry_previous = registry_current.clone();
        result.candidate_channel
    };
    advance_to(&mut state, MigrationState::UpgradeSucceeded, None)?;

    state.candidate_channel = Some(candidate.clone());
    save_state(&root, &state)?;

    // Update registry.
    let mut registry = load_registry_or_default(&root)?;
    {
        let channels = registry.providers.entry(provider.to_string()).or_default();
        channels.previous = Some(registry_previous);
        channels.current = Some(registry_current);
        channels.candidate = Some(candidate.clone());
    }
    save_registry(&root, &registry).map_err(|e| e.to_string())?;

    advance_to(&mut state, MigrationState::CandidateDiscovered, None)?;
    save_state(&root, &state)?;

    // Step 4: smoke candidate.
    let smoke_cand = run_smoke(
        provider,
        "candidate",
        &candidate.path,
        &candidate.canonical_path,
    );
    let _ = save_smoke_result(&root, &smoke_cand);
    if !crate::services::provider_cli::smoke::smoke_passed(&smoke_cand) {
        return Err(format!("smoke check failed on candidate {provider} binary"));
    }
    advance_to(&mut state, MigrationState::SmokeCandidatePassed, None)?;
    save_state(&root, &state)?;
    eprintln!("[4/7] Smoke check on candidate binary passed");

    // Step 5: canary selection and scoped candidate override.
    let selected_agent_id =
        resolve_canary_agent_id(provider, canary_agent, state.selected_agent_id.as_deref())?;
    state.selected_agent_id = Some(selected_agent_id.clone());
    apply_canary_override(&root, provider, &selected_agent_id)?;
    advance_to(&mut state, MigrationState::CanarySelected, None)?;
    save_state(&root, &state)?;
    eprintln!(
        "[5/7] Canary agent: {}",
        state.selected_agent_id.as_deref().unwrap_or("(none set)")
    );

    // Step 6: canary resolver lifecycle. Known old-channel launch artifacts
    // must be inactive, or the operator must explicitly force recreation.
    let canary_guard =
        crate::services::provider_cli::session_guard::evaluate_session_migration_guards(
            &root,
            provider,
            std::slice::from_ref(&selected_agent_id),
            "candidate",
        );
    if !canary_guard.is_clear() {
        transition(
            &mut state,
            MigrationState::Failed,
            Some(canary_guard.evidence_json()),
        )?;
        let clear_result = clear_canary_override(&root, provider, &selected_agent_id);
        save_state(&root, &state)?;
        let suffix = clear_result.err().map_or(String::new(), |error| {
            format!("; additionally failed to clear canary override: {error}")
        });
        return Err(format!(
            "safe session guard blocked canary recreate: {}{suffix}",
            canary_guard.blockers.join("; ")
        ));
    }
    advance_to(
        &mut state,
        MigrationState::CanarySessionSafeEnding,
        Some(canary_guard.evidence_json()),
    )?;
    advance_to(
        &mut state,
        MigrationState::CanarySessionRecreated,
        Some(canary_guard.evidence_json()),
    )?;
    advance_to(&mut state, MigrationState::CanaryActive, None)?;
    save_state(&root, &state)?;
    eprintln!("[6/7] Canary override active — run one canary turn before promotion");

    // Step 7: auto-promote if requested.
    if skip_confirm {
        return Err(format!(
            "--skip-confirm requires a recorded candidate canary launch artifact; run a canary turn, then `agentdesk provider-cli resume {provider} --skip-confirm`"
        ));
    }
    eprintln!(
        "[7/7] Stopped at CanaryActive — run a canary turn, then `agentdesk provider-cli promote {provider} --evidence <note>`"
    );

    print_json(&json!({
        "provider": provider,
        "state": format!("{:?}", state.state),
        "candidate_version": candidate.version,
    }));
    Ok(())
}

/// Resume migration from the current persisted state.
fn cmd_resume(provider: &str, skip_confirm: bool) -> Result<(), String> {
    let root = runtime_root()?;
    let state = require_state(&root, provider)?;

    eprintln!(
        "Resuming {provider} migration from state: {:?}",
        state.state
    );

    match state.state {
        MigrationState::CanaryActive
        | MigrationState::CanaryPassed
        | MigrationState::AwaitingOperatorPromote => {
            let is_active = state.state == MigrationState::CanaryActive;
            if skip_confirm {
                let ev = if is_active {
                    "resumed with --skip-confirm after canary decision"
                } else {
                    "resumed with --skip-confirm"
                };
                return cmd_promote(provider, Some(ev));
            }
            if is_active {
                eprintln!(
                    "Migration is at CanaryActive. Run a canary turn, then use --skip-confirm or run `agentdesk provider-cli promote {provider} --evidence <note>`."
                );
            } else {
                eprintln!(
                    "Migration is at {:?}. Use --skip-confirm or run `agentdesk provider-cli promote {provider}`.",
                    state.state
                );
            }
            print_json(
                &json!({ "provider": provider, "state": migration_state_wire_value(&state.state) }),
            );
            Ok(())
        }
        MigrationState::ProviderAgentsMigrated => {
            eprintln!("Migration already complete.");
            print_json(&json!({ "provider": provider, "state": "provider_agents_migrated" }));
            Ok(())
        }
        MigrationState::RolledBack | MigrationState::Failed => Err(format!(
            "Migration is in terminal state {:?}; start a new migration with `agentdesk provider-cli run {provider}`.",
            state.state
        )),
        other => {
            let skip_upgrade = migration_state_rank(&other)
                .zip(migration_state_rank(&MigrationState::UpgradeSucceeded))
                .is_some_and(|(current, upgraded)| current >= upgraded);
            eprintln!(
                "State {:?} is mid-migration; re-running orchestration from scratch (skip_upgrade={}).",
                other, skip_upgrade
            );
            cmd_run(
                provider,
                None,
                state.selected_agent_id.as_deref(),
                skip_upgrade,
                skip_confirm,
            )
        }
    }
}

fn advance_to(
    state: &mut ProviderCliMigrationState,
    next: MigrationState,
    evidence: Option<String>,
) -> Result<(), String> {
    upgrade::advance_to(state, next, evidence).map_err(|e| format!("advance_to: {e}"))
}

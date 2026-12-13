//! Compares the `agents` table with the YAML roster and syncs it when asked.

use super::*;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;

fn skip_roster(report: &mut ConfigAuditReport) {
    report
        .actions
        .push("skipped DB agent audit because PostgreSQL is not enabled".to_string());
}

pub(super) fn audit_db_agents(config: &Config, report: &mut ConfigAuditReport) {
    if !crate::db::postgres::database_enabled(config) {
        return skip_roster(report);
    }
    let deadline = crate::utils::bridge_deadline::current();
    if deadline.is_some_and(|limit| Instant::now() >= limit) {
        return load_failed(
            report,
            "bridge deadline passed before async bridge started".to_owned(),
        );
    }

    let warnings_before = report.warnings.len();
    let config = config.clone();
    let saved = Arc::new(Mutex::new(std::mem::take(report)));
    let working = Arc::clone(&saved);
    let result = crate::utils::async_bridge::block_on_result(
        async move {
            let mut report = working.lock().await;
            audit_db_agents_with(&config, &mut report, deadline, || {
                crate::db::postgres::connect(&config)
            })
            .await;
            Ok(())
        },
        |error| error,
    );
    *report = Arc::into_inner(saved)
        .expect("the roster bridge releases its report on return")
        .into_inner();

    if let Err(error) = result
        && report.warnings.len() == warnings_before
    {
        if report.storage.synced_agents.is_some() {
            verify_failed(report, error);
        } else {
            load_failed(report, error);
        }
    }
}

async fn before<T>(
    deadline: Option<Instant>,
    operation: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let Some(limit) = deadline else {
        return operation.await;
    };
    if Instant::now() < limit
        && let Ok(result) = tokio::time::timeout_at(limit.into(), operation).await
        && Instant::now() < limit
    {
        return result;
    }
    Err("bridge deadline exceeded during async bridge operation".to_owned())
}

fn load_failed(report: &mut ConfigAuditReport, error: String) {
    report.warnings.push(format!(
        "Failed to load agents from PostgreSQL during config audit: {error}; legacy fallback disabled"
    ));
}

fn verify_failed(report: &mut ConfigAuditReport, error: String) {
    report.warnings.push(format!(
        "Failed to verify PostgreSQL agents after config sync: {error}"
    ));
}

pub(super) async fn audit_db_agents_with<F>(
    config: &Config,
    report: &mut ConfigAuditReport,
    deadline: Option<Instant>,
    connect: impl FnOnce() -> F,
) where
    F: Future<Output = Result<Option<PgPool>, String>>,
{
    if !crate::db::postgres::database_enabled(config) {
        return skip_roster(report);
    }
    match before(deadline, connect()).await {
        Ok(Some(pool)) => {
            audit_roster(config, report, &pool, deadline).await;
            let _ = before(deadline, async {
                pool.close().await;
                Ok(())
            })
            .await;
        }
        Ok(None) => skip_roster(report),
        Err(error) => load_failed(report, error),
    }
}

pub(super) async fn audit_with_pool(audit: &mut AuditRunOutcome, pool: &PgPool) {
    if !crate::db::postgres::database_enabled(&audit.config) {
        return skip_roster(&mut audit.report);
    }
    audit_roster(
        &audit.config,
        &mut audit.report,
        pool,
        crate::utils::bridge_deadline::current(),
    )
    .await;
}

async fn audit_roster(
    config: &Config,
    report: &mut ConfigAuditReport,
    pool: &PgPool,
    deadline: Option<Instant>,
) {
    let yaml_present = report.sources.yaml_present;
    let dry_run = report.dry_run;
    let db_agents = match before(deadline, load_db_agents_pg(pool)).await {
        Ok(agents) => agents,
        Err(error) => return load_failed(report, error),
    };
    let yaml_agents = config
        .agents
        .iter()
        .map(|agent| (agent.id.clone(), ComparableAgent::from_yaml(agent)))
        .collect::<BTreeMap<_, _>>();

    let pre_sync_drift = compute_db_agent_drift(&yaml_agents, &db_agents, yaml_present);

    if dry_run || !yaml_present {
        apply_db_agent_drift(report, pre_sync_drift);
        return;
    }

    // #3692: this config-audit sync runs before `startup_reseed`, so it needs the
    // same leader-ownership gate. Only a single-node deployment or the configured
    // cluster leader runs the destructive config→DB agent sync. A cluster
    // worker/auto node reports drift (without warnings — divergence from the
    // leader-owned roster is expected on a worker) and must not mutate the shared
    // agents table, otherwise it clobbers the leader's roster.
    if !crate::services::settings::startup::shared_config_sync_enabled(config) {
        report.actions.push(
            "skipped DB agent sync on non-leader cluster node; the leader owns the shared agents roster (#3692)"
                .to_string(),
        );
        apply_db_agent_drift(report, pre_sync_drift.without_warnings());
        return;
    }

    let sync = crate::db::postgres::sync_agents_from_config_pg(pool, &config.agents);
    match before(deadline, sync).await {
        Ok(count) => {
            report.storage.synced_agents = Some(count);
            report.actions.push(format!(
                "synced {} agent definitions from agentdesk.yaml into the PostgreSQL agents table",
                count
            ));
            match before(deadline, load_db_agents_pg(pool)).await {
                Ok(post_sync_agents) => {
                    let post_sync_drift =
                        compute_db_agent_drift(&yaml_agents, &post_sync_agents, yaml_present);
                    apply_db_agent_drift(report, post_sync_drift);
                }
                Err(error) => {
                    apply_db_agent_drift(report, pre_sync_drift.without_warnings());
                    verify_failed(report, error);
                }
            }
        }
        Err(error) => {
            apply_db_agent_drift(report, pre_sync_drift);
            report.warnings.push(format!(
                "Failed to sync agents from agentdesk.yaml into PostgreSQL: {error}; legacy fallback disabled"
            ));
        }
    }
}

pub(super) fn compute_db_agent_drift(
    yaml_agents: &BTreeMap<String, ComparableAgent>,
    db_agents: &BTreeMap<String, ComparableAgent>,
    yaml_present: bool,
) -> DbAgentDrift {
    let mut drift = DbAgentDrift::default();

    for (agent_id, yaml_agent) in yaml_agents {
        match db_agents.get(agent_id) {
            None => {
                drift.storage.missing_agents.push(agent_id.clone());
                if yaml_present {
                    drift.warnings.push(format!(
                        "DB is missing agent '{}' from agentdesk.yaml; agentdesk.yaml will restore it",
                        agent_id
                    ));
                }
            }
            Some(db_agent) => {
                let differing_fields = compare_comparable_agents(yaml_agent, db_agent);
                if !differing_fields.is_empty() {
                    drift.storage.mismatched_agents.push(agent_id.clone());
                    drift.warnings.push(format!(
                        "DB agent '{}' differs from agentdesk.yaml on {}; agentdesk.yaml wins",
                        agent_id,
                        differing_fields.join(", ")
                    ));
                }
            }
        }
    }

    for agent_id in db_agents.keys() {
        if yaml_agents.contains_key(agent_id) {
            continue;
        }
        if yaml_present {
            drift.storage.extra_agents.push(agent_id.clone());
            drift.warnings.push(format!(
                "DB contains extra agent '{}' not present in agentdesk.yaml; agentdesk.yaml will remove it",
                agent_id
            ));
        }
    }

    drift.storage.missing_agents.sort();
    drift.storage.extra_agents.sort();
    drift.storage.mismatched_agents.sort();
    drift
}

pub(super) fn apply_db_agent_drift(report: &mut ConfigAuditReport, drift: DbAgentDrift) {
    report.storage.missing_agents = drift.storage.missing_agents;
    report.storage.extra_agents = drift.storage.extra_agents;
    report.storage.mismatched_agents = drift.storage.mismatched_agents;
    report.warnings.extend(drift.warnings);
}

async fn load_db_agents_pg(pool: &PgPool) -> Result<BTreeMap<String, ComparableAgent>, String> {
    let rows = crate::db::agents::load_all_agent_channel_bindings_pg(pool)
        .await
        .map_err(|error| format!("Failed to query postgres agent audit rows: {error}"))?;

    let mut agents = BTreeMap::new();
    for (id, bindings) in rows {
        agents.insert(
            id.clone(),
            ComparableAgent {
                id,
                provider: normalize_provider(bindings.provider.as_deref())
                    .unwrap_or_else(|| "claude".to_string()),
                discord_channel_id: normalize_optional_string(bindings.discord_channel_id),
                discord_channel_alt: normalize_optional_string(bindings.discord_channel_alt),
                discord_channel_cc: normalize_optional_string(bindings.discord_channel_cc),
                discord_channel_cdx: normalize_optional_string(bindings.discord_channel_cdx),
            },
        );
    }
    Ok(agents)
}

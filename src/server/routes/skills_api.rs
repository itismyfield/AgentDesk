use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgPool, Row};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use super::skills_manifest_audit::{audit_skill_manifest_agents, manifest_audit_request};
use super::{
    AppState,
    skill_usage_analytics::{
        SkillUsageSummary, collect_direct_agent_skill_usage_summary_pg,
        collect_direct_skill_usage_summary_pg,
    },
};
use crate::error::{AppError, AppResult, ErrorCode};

fn skill_description_from_markdown(content: &str) -> String {
    content
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && !line.starts_with('#')
                && !line.starts_with("name:")
                && !line.starts_with("description:")
                && !line.starts_with("---")
        })
        .map(ToString::to_string)
        .unwrap_or_else(|| "Skill".to_string())
}

fn codex_skill_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() && path.file_name().and_then(|name| name.to_str()) == Some("SKILL.md") {
        return Some(path.to_path_buf());
    }
    let candidate = path.join("SKILL.md");
    if candidate.is_file() {
        Some(candidate)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct DiscoveredSkill {
    id: String,
    description: String,
    source_path: String,
    updated_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SkillRootKind {
    ManagedDirectory,
    CachedDirectory,
    Directory,
    MarkdownFile,
}

fn push_skill_root(
    roots: &mut Vec<(PathBuf, SkillRootKind)>,
    seen: &mut HashSet<PathBuf>,
    path: PathBuf,
    kind: SkillRootKind,
) {
    if seen.insert(path.clone()) {
        roots.push((path, kind));
    }
}

#[derive(Debug, Default)]
struct DiscoveryResult {
    skills: Vec<DiscoveredSkill>,
    any_root_errored: bool,
}

macro_rules! __adk_probe_item_86_1 {
    ($__vis0:vis) => {
$__vis0 fn skill_roots(
    runtime_root: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Vec<(PathBuf, SkillRootKind)> {
    let mut roots = Vec::new();
    let mut seen_roots = HashSet::new();
    if let Some(runtime_root) = runtime_root {
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            crate::runtime_layout::managed_skills_root(&runtime_root),
            SkillRootKind::CachedDirectory,
        );
    }
    if let Some(home) = home {
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            home.join("ObsidianVault")
                .join("RemoteVault")
                .join("99_Skills"),
            SkillRootKind::ManagedDirectory,
        );
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            home.join(".adk").join("release").join("skills"),
            SkillRootKind::CachedDirectory,
        );
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            home.join(".codex").join("skills"),
            SkillRootKind::Directory,
        );
        push_skill_root(
            &mut roots,
            &mut seen_roots,
            home.join(".claude").join("commands"),
            SkillRootKind::MarkdownFile,
        );
    }
    roots
}
    };
}
#[cfg(not(feature = "test-support"))]
__adk_probe_item_86_1!(pub(super));
#[cfg(feature = "test-support")]
__adk_probe_item_86_1!(pub);

fn discover_skills_from_disk() -> DiscoveryResult {
    let runtime_root = crate::config::runtime_root();
    if let Some(root) = runtime_root.as_deref() {
        let _ = crate::runtime_layout::sync_managed_skills(root);
    }
    let mut discovered = Vec::new();
    let mut any_root_errored = false;
    let mut seen_ids = HashSet::new();
    for (root, kind) in skill_roots(runtime_root, dirs::home_dir()) {
        if !root.is_dir() {
            continue;
        }
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::warn!(
                    root = %root.display(),
                    error = %err,
                    "sync_skills_from_disk: failed to enumerate skill root; skipping prune"
                );
                any_root_errored = true;
                continue;
            }
        };

        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            let skill_path = match kind {
                SkillRootKind::MarkdownFile => {
                    if path.extension().and_then(|ext| ext.to_str()) == Some("md") {
                        Some(path.clone())
                    } else {
                        None
                    }
                }
                SkillRootKind::Directory
                | SkillRootKind::ManagedDirectory
                | SkillRootKind::CachedDirectory => codex_skill_file(&path),
            };
            let Some(skill_path) = skill_path else {
                continue;
            };

            let id_opt = match kind {
                SkillRootKind::MarkdownFile => {
                    skill_path.file_stem().and_then(|stem| stem.to_str())
                }
                SkillRootKind::Directory
                | SkillRootKind::ManagedDirectory
                | SkillRootKind::CachedDirectory => skill_path
                    .parent()
                    .and_then(|parent| parent.file_name())
                    .and_then(|stem| stem.to_str()),
            };
            let Some(id) = id_opt else {
                continue;
            };

            let id = id.to_string();
            if !seen_ids.insert(id.clone()) {
                continue;
            }

            let description = fs::read_to_string(&skill_path)
                .ok()
                .map(|content| skill_description_from_markdown(&content))
                .unwrap_or_else(|| id.clone());
            let source_path = skill_path.to_string_lossy().to_string();
            let updated_at = fs::metadata(&skill_path)
                .ok()
                .and_then(|meta| meta.modified().ok())
                .map(|modified| DateTime::<Utc>::from(modified).to_rfc3339());

            discovered.push(DiscoveredSkill {
                id,
                description,
                source_path,
                updated_at,
            });
        }
    }

    DiscoveryResult {
        skills: discovered,
        any_root_errored,
    }
}

#[derive(Default)]
struct UsageAggregate {
    calls: i64,
    last_used_at: Option<i64>,
}

fn ranking_days(window: &str) -> Option<i64> {
    match window {
        "30d" => Some(30),
        "90d" => Some(90),
        "all" => None,
        _ => Some(7),
    }
}

#[derive(Debug, Clone)]
struct SkillMetadata {
    name: String,
    description: String,
}

pub(super) async fn sync_skills_from_disk_pg(
    pool: &PgPool,
) -> Result<HashSet<String>, sqlx::Error> {
    sync_skills_from_disk_with_prune_pg(pool, true).await
}

async fn sync_skills_from_disk_with_prune_pg(
    pool: &PgPool,
    prune_missing: bool,
) -> Result<HashSet<String>, sqlx::Error> {
    let discovery = discover_skills_from_disk();
    let mut disk_skill_ids = HashSet::new();

    for skill in discovery.skills {
        disk_skill_ids.insert(skill.id.clone());
        sqlx::query(
            "INSERT INTO skills (id, name, description, source_path, trigger_patterns, updated_at, deleted_at)
             VALUES ($1, $2, $3, $4, NULL, $5::TIMESTAMPTZ, NULL)
             ON CONFLICT(id) DO UPDATE SET
               name = EXCLUDED.name,
               description = EXCLUDED.description,
               source_path = EXCLUDED.source_path,
               updated_at = EXCLUDED.updated_at,
               deleted_at = NULL",
        )
        .bind(&skill.id)
        .bind(&skill.id)
        .bind(&skill.description)
        .bind(&skill.source_path)
        .bind(skill.updated_at.as_deref())
        .execute(pool)
        .await?;
    }

    if prune_missing {
        if discovery.any_root_errored {
            tracing::warn!(
                "sync_skills_from_disk: pruning skipped due to partial disk failure \
                 (at least one skill root failed to enumerate)"
            );
        } else {
            prune_missing_skills_pg(pool, &disk_skill_ids).await?;
        }
    }

    Ok(disk_skill_ids)
}

async fn prune_missing_skills_pg(pool: &PgPool, seen: &HashSet<String>) -> Result<(), sqlx::Error> {
    let rows = sqlx::query("SELECT id FROM skills WHERE deleted_at IS NULL")
        .fetch_all(pool)
        .await?;
    let now_secs = Utc::now().timestamp();
    for row in rows {
        let skill_id = row.try_get::<String, _>("id").unwrap_or_default();
        if seen.contains(&skill_id) {
            continue;
        }
        sqlx::query("UPDATE skills SET deleted_at = $2 WHERE id = $1 AND deleted_at IS NULL")
            .bind(skill_id)
            .bind(now_secs)
            .execute(pool)
            .await?;
    }
    Ok(())
}

async fn load_skill_metadata_pg(
    pool: &PgPool,
) -> Result<HashMap<String, SkillMetadata>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id,
                COALESCE(name, id) AS skill_name,
                COALESCE(description, name, id) AS skill_desc
         FROM skills
         WHERE deleted_at IS NULL",
    )
    .fetch_all(pool)
    .await?;

    let mut metadata = HashMap::new();
    for row in rows {
        let skill_id = row.try_get::<String, _>("id").unwrap_or_default();
        metadata.insert(
            skill_id,
            SkillMetadata {
                name: row.try_get::<String, _>("skill_name").unwrap_or_default(),
                description: row.try_get::<String, _>("skill_desc").unwrap_or_default(),
            },
        );
    }
    Ok(metadata)
}

async fn load_stale_skill_ids_pg(
    pool: &PgPool,
    disk_skill_ids: &HashSet<String>,
) -> Result<Vec<String>, sqlx::Error> {
    let rows = sqlx::query("SELECT id FROM skills ORDER BY id ASC")
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|row| row.try_get::<String, _>("id").ok())
        .filter(|skill_id| !disk_skill_ids.contains(skill_id))
        .collect())
}

fn aggregate_usage_summaries(records: Vec<SkillUsageSummary>) -> HashMap<String, UsageAggregate> {
    records
        .into_iter()
        .map(|record| {
            (
                record.skill_id,
                UsageAggregate {
                    calls: record.calls,
                    last_used_at: record.last_used_at,
                },
            )
        })
        .collect()
}

/// GET /api/skills/catalog
#[derive(Debug, Default, Deserialize)]
pub struct SkillCatalogQuery {
    include_stale: Option<bool>,
}

pub async fn catalog(
    State(state): State<AppState>,
    Query(params): Query<SkillCatalogQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "postgres pool unavailable",
        ));
    };
    let disk_skill_ids = sync_skills_from_disk_pg(pool).await.map_err(|error| {
        AppError::internal(format!("skill sync failed: {error}")).with_code(ErrorCode::Database)
    })?;
    let include_stale = params.include_stale.unwrap_or(false);
    // Dashboard catalog requests should stay cheap. Use the canonical
    // skill_usage table instead of reparsing large transcript JSON on every
    // page load.
    let (metadata_result, usage_result) = tokio::join!(
        load_skill_metadata_pg(pool),
        collect_direct_skill_usage_summary_pg(pool, None),
    );
    let metadata = metadata_result.map_err(|error| {
        AppError::internal(format!("metadata query failed: {error}")).with_code(ErrorCode::Database)
    })?;
    let usage = usage_result.map_err(|error| {
        AppError::internal(format!("usage query failed: {error}")).with_code(ErrorCode::Database)
    })?;
    let totals = aggregate_usage_summaries(usage);
    let known_ids: HashSet<String> = metadata.keys().cloned().collect();

    let mut catalog = metadata
        .into_iter()
        .map(|(skill_id, metadata)| {
            let aggregate = totals.get(&skill_id);
            let disk_present = disk_skill_ids.contains(&skill_id);
            json!({
                "name": metadata.name,
                "description": metadata.description,
                "description_ko": metadata.description,
                "total_calls": aggregate.map_or(0, |item| item.calls),
                "last_used_at": aggregate.and_then(|item| item.last_used_at),
                "disk_present": disk_present,
            })
        })
        .collect::<Vec<_>>();

    for (skill_id, aggregate) in totals {
        if known_ids.contains(&skill_id) {
            continue;
        }
        catalog.push(json!({
            "name": skill_id,
            "description": skill_id,
            "description_ko": skill_id,
            "total_calls": aggregate.calls,
            "last_used_at": aggregate.last_used_at,
            "disk_present": false,
        }));
    }

    if !include_stale {
        catalog.retain(|entry| entry["disk_present"].as_bool().unwrap_or(false));
    }

    catalog.sort_by(|left, right| {
        let left_calls = left["total_calls"].as_i64().unwrap_or(0);
        let right_calls = right["total_calls"].as_i64().unwrap_or(0);
        right_calls
            .cmp(&left_calls)
            .then_with(|| {
                right["last_used_at"]
                    .as_i64()
                    .unwrap_or_default()
                    .cmp(&left["last_used_at"].as_i64().unwrap_or_default())
            })
            .then_with(|| {
                left["name"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(right["name"].as_str().unwrap_or_default())
            })
    });

    Ok((
        StatusCode::OK,
        Json(json!({
            "catalog": catalog,
            "include_stale": include_stale,
        })),
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct RankingQuery {
    window: Option<String>,
    limit: Option<i64>,
    include_stale: Option<bool>,
}

/// GET /api/skills/ranking?window=7d&limit=20
pub async fn ranking(
    State(state): State<AppState>,
    Query(params): Query<RankingQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "postgres pool unavailable",
        ));
    };
    let disk_skill_ids = sync_skills_from_disk_pg(pool).await.map_err(|error| {
        AppError::internal(format!("skill sync failed: {error}")).with_code(ErrorCode::Database)
    })?;

    let window = params.window.as_deref().unwrap_or("7d");
    let limit = params.limit.unwrap_or(20);
    let include_stale = params.include_stale.unwrap_or(false);
    // Metadata + direct usage summaries don't depend on each other. Keep the
    // dashboard path on SQL aggregates so 30d/90d views don't parse transcript
    // blobs synchronously in the request handler.
    let days = ranking_days(window);
    let (metadata_result, usage_result, by_agent_usage_result) = tokio::join!(
        load_skill_metadata_pg(pool),
        collect_direct_skill_usage_summary_pg(pool, days),
        collect_direct_agent_skill_usage_summary_pg(pool, days),
    );
    let metadata = metadata_result.map_err(|error| {
        AppError::internal(format!("metadata query failed: {error}")).with_code(ErrorCode::Database)
    })?;
    let usage = usage_result.map_err(|error| {
        AppError::internal(format!("usage query failed: {error}")).with_code(ErrorCode::Database)
    })?;
    let by_agent_usage = by_agent_usage_result.map_err(|error| {
        AppError::internal(format!("agent usage query failed: {error}"))
            .with_code(ErrorCode::Database)
    })?;

    let mut overall = aggregate_usage_summaries(usage)
        .into_iter()
        .map(|(skill_id, aggregate)| {
            let metadata = metadata
                .get(&skill_id)
                .cloned()
                .unwrap_or_else(|| SkillMetadata {
                    name: skill_id.clone(),
                    description: skill_id.clone(),
                });
            json!({
                "skill_name": metadata.name,
                "skill_desc_ko": metadata.description,
                "calls": aggregate.calls,
                "last_used_at": aggregate.last_used_at,
                "disk_present": disk_skill_ids.contains(&skill_id),
            })
        })
        .collect::<Vec<_>>();
    if !include_stale {
        overall.retain(|entry| entry["disk_present"].as_bool().unwrap_or(false));
    }
    overall.sort_by(|left, right| {
        let left_calls = left["calls"].as_i64().unwrap_or(0);
        let right_calls = right["calls"].as_i64().unwrap_or(0);
        right_calls
            .cmp(&left_calls)
            .then_with(|| {
                right["last_used_at"]
                    .as_i64()
                    .unwrap_or_default()
                    .cmp(&left["last_used_at"].as_i64().unwrap_or_default())
            })
            .then_with(|| {
                left["skill_name"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(right["skill_name"].as_str().unwrap_or_default())
            })
    });
    overall.truncate(limit.max(0) as usize);

    let mut by_agent = by_agent_usage
        .into_iter()
        .filter_map(|summary| {
            let agent_role_id = summary.agent_id?;
            let agent_name = summary.agent_name.unwrap_or_else(|| agent_role_id.clone());
            let metadata =
                metadata
                    .get(&summary.skill_id)
                    .cloned()
                    .unwrap_or_else(|| SkillMetadata {
                        name: summary.skill_id.clone(),
                        description: summary.skill_id.clone(),
                    });
            Some(json!({
                "agent_role_id": agent_role_id,
                "agent_name": agent_name,
                "skill_name": metadata.name,
                "skill_desc_ko": metadata.description,
                "calls": summary.calls,
                "last_used_at": summary.last_used_at,
                "disk_present": disk_skill_ids.contains(&summary.skill_id),
            }))
        })
        .collect::<Vec<_>>();
    if !include_stale {
        by_agent.retain(|entry| entry["disk_present"].as_bool().unwrap_or(false));
    }
    by_agent.sort_by(|left, right| {
        let left_calls = left["calls"].as_i64().unwrap_or(0);
        let right_calls = right["calls"].as_i64().unwrap_or(0);
        right_calls
            .cmp(&left_calls)
            .then_with(|| {
                right["last_used_at"]
                    .as_i64()
                    .unwrap_or_default()
                    .cmp(&left["last_used_at"].as_i64().unwrap_or_default())
            })
            .then_with(|| {
                left["agent_name"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(right["agent_name"].as_str().unwrap_or_default())
            })
            .then_with(|| {
                left["skill_name"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(right["skill_name"].as_str().unwrap_or_default())
            })
    });
    by_agent.truncate(100);

    Ok((
        StatusCode::OK,
        Json(json!({
            "window": window,
            "include_stale": include_stale,
            "overall": overall,
            "byAgent": by_agent,
        })),
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct PruneSkillsQuery {
    dry_run: Option<bool>,
}

/// POST /api/skills/prune?dry_run=true
pub async fn prune(
    State(state): State<AppState>,
    Query(params): Query<PruneSkillsQuery>,
) -> AppResult<(StatusCode, Json<serde_json::Value>)> {
    let Some(pool) = state.pg_pool_ref() else {
        return Err(AppError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::Database,
            "postgres pool unavailable",
        ));
    };

    let dry_run = params.dry_run.unwrap_or(false);
    let disk_skill_ids = sync_skills_from_disk_with_prune_pg(pool, !dry_run)
        .await
        .map_err(|error| {
            AppError::internal(format!("skill sync failed: {error}")).with_code(ErrorCode::Database)
        })?;
    let stale_skill_ids = load_stale_skill_ids_pg(pool, &disk_skill_ids)
        .await
        .map_err(|error| {
            AppError::internal(format!("stale skill query failed: {error}"))
                .with_code(ErrorCode::Database)
        })?;

    // The same read-only audit serves doctor, startup warnings and this response.
    // Unavailable sources remain explicit even when there are no findings.
    let manifest_audit =
        audit_skill_manifest_agents(manifest_audit_request(&state.config, pool).await);

    Ok((
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "dry_run": dry_run,
            "stale_skill_ids": stale_skill_ids,
            "stale_count": stale_skill_ids.len(),
            "soft_deleted_from_skills": if dry_run { 0 } else { stale_skill_ids.len() },
            "skill_usage_policy": "preserved",
            "manifest_agents_audit": manifest_audit.to_json(),
        })),
    ))
}

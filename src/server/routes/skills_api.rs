use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::{PgPool, Row};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use super::{
    AppState,
    respond::require_db_pool,
    skill_usage_analytics::{
        SkillUsageSummary, UsageAggregate, UsageScope, collect_skill_usage_summary_pg,
    },
};
use crate::error::{AppError, AppResult};
use crate::services::skills_manifest_audit::{SkillRootKind, skill_roots};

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
    candidate.is_file().then_some(candidate)
}

#[derive(Debug, Clone)]
struct DiscoveredSkill {
    id: String,
    description: String,
    source_path: String,
    updated_at: Option<String>,
}

#[derive(Debug, Default)]
struct DiscoveryResult {
    skills: Vec<DiscoveredSkill>,
    any_root_errored: bool,
    seen_ids: HashSet<String>,
}

fn discover_skills_from_disk() -> DiscoveryResult {
    let runtime_root = crate::config::runtime_root();
    if let Some(root) = runtime_root.as_deref() {
        let _ = crate::runtime_layout::sync_managed_skills(root);
    }
    let mut discovery = DiscoveryResult::default();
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
                discovery.any_root_errored = true;
                continue;
            }
        };

        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            let skill_path = match kind {
                SkillRootKind::MarkdownFile => {
                    (path.extension().and_then(|ext| ext.to_str()) == Some("md")).then_some(path)
                }
                SkillRootKind::Directory
                | SkillRootKind::ManagedDirectory
                | SkillRootKind::CachedDirectory => codex_skill_file(&path),
            };
            let Some(skill_path) = skill_path else {
                continue;
            };

            let Some(id) = (match kind {
                SkillRootKind::MarkdownFile => skill_path.file_stem(),
                SkillRootKind::Directory
                | SkillRootKind::ManagedDirectory
                | SkillRootKind::CachedDirectory => {
                    skill_path.parent().and_then(|parent| parent.file_name())
                }
            })
            .and_then(|stem| stem.to_str()) else {
                continue;
            };

            let id = id.to_string();
            if !discovery.seen_ids.insert(id.clone()) {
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

            discovery.skills.push(DiscoveredSkill {
                id,
                description,
                source_path,
                updated_at,
            });
        }
    }

    discovery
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
    let discovery = discover_skills_from_disk();
    for skill in discovery.skills {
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

    if discovery.any_root_errored {
        tracing::warn!(
            "sync_skills_from_disk: pruning skipped due to partial disk failure \
             (at least one skill root failed to enumerate)"
        );
    } else {
        prune_missing_skills_pg(pool, &discovery.seen_ids).await?;
    }

    Ok(discovery.seen_ids)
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

async fn load_skill_metadata_pg(pool: &PgPool) -> AppResult<HashMap<String, SkillMetadata>> {
    let rows = sqlx::query(
        "SELECT id,
                COALESCE(name, id) AS skill_name,
                COALESCE(description, name, id) AS skill_desc
         FROM skills
         WHERE deleted_at IS NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| AppError::database(format!("metadata query failed: {error}")))?;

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

/// GET /api/skills/catalog
#[derive(Debug, Default, Deserialize)]
pub struct SkillCatalogQuery {
    include_stale: Option<bool>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct SkillCatalogResponse {
    catalog: Vec<SkillCatalogEntry>,
    include_stale: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
struct SkillCatalogEntry {
    name: String,
    description: String,
    description_ko: String,
    total_calls: i64,
    last_used_at: Option<i64>,
    disk_present: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
pub struct SkillRankingResponse {
    window: String,
    include_stale: bool,
    overall: Vec<SkillRankingOverallRow>,
    #[serde(rename = "byAgent")]
    by_agent: Vec<SkillRankingByAgentRow>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
struct SkillRankingOverallRow {
    skill_name: String,
    skill_desc_ko: String,
    calls: i64,
    last_used_at: Option<i64>,
    disk_present: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(serde::Serialize)]
struct SkillRankingByAgentRow {
    agent_role_id: String,
    agent_name: String,
    #[serde(flatten)]
    skill: SkillRankingOverallRow,
}

impl SkillRankingOverallRow {
    fn new(
        skill_id: &str,
        metadata: Option<SkillMetadata>,
        aggregate: UsageAggregate,
        disk_present: bool,
    ) -> Self {
        let metadata = metadata.unwrap_or_else(|| SkillMetadata {
            name: skill_id.to_owned(),
            description: skill_id.to_owned(),
        });
        Self {
            skill_name: metadata.name,
            skill_desc_ko: metadata.description,
            calls: aggregate.calls,
            last_used_at: aggregate.last_used_at,
            disk_present,
        }
    }

    fn compare_usage(&self, other: &Self) -> Ordering {
        other.calls.cmp(&self.calls).then_with(|| {
            other
                .last_used_at
                .unwrap_or_default()
                .cmp(&self.last_used_at.unwrap_or_default())
        })
    }

    fn compare_overall(&self, other: &Self) -> Ordering {
        self.compare_usage(other)
            .then_with(|| self.skill_name.cmp(&other.skill_name))
    }
}

impl From<SkillRankingOverallRow> for SkillCatalogEntry {
    fn from(row: SkillRankingOverallRow) -> Self {
        Self {
            name: row.skill_name,
            description: row.skill_desc_ko.clone(),
            description_ko: row.skill_desc_ko,
            total_calls: row.calls,
            last_used_at: row.last_used_at,
            disk_present: row.disk_present,
        }
    }
}

fn overall_rows(
    metadata: &mut HashMap<String, SkillMetadata>,
    usage: Vec<SkillUsageSummary>,
    disk_skill_ids: &HashSet<String>,
    include_stale: bool,
    catalog: bool,
) -> Vec<SkillRankingOverallRow> {
    let mut totals: HashMap<_, _> = usage
        .into_iter()
        .map(|summary| (summary.skill_id, summary.aggregate))
        .collect();
    let mut rows = Vec::new();
    if catalog {
        rows.extend(metadata.drain().map(|(skill_id, metadata)| {
            SkillRankingOverallRow::new(
                &skill_id,
                Some(metadata),
                totals.remove(&skill_id).unwrap_or_default(),
                disk_skill_ids.contains(&skill_id),
            )
        }));
    }
    rows.extend(totals.into_iter().map(|(skill_id, aggregate)| {
        SkillRankingOverallRow::new(
            &skill_id,
            metadata.get(&skill_id).cloned(),
            aggregate,
            !catalog && disk_skill_ids.contains(&skill_id),
        )
    }));
    if !include_stale {
        rows.retain(|entry| entry.disk_present);
    }
    rows.sort_by(SkillRankingOverallRow::compare_overall);
    rows
}

pub async fn catalog(
    State(state): State<AppState>,
    Query(params): Query<SkillCatalogQuery>,
) -> AppResult<(StatusCode, Json<SkillCatalogResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let disk_skill_ids = sync_skills_from_disk_pg(pool)
        .await
        .map_err(|error| AppError::database(format!("skill sync failed: {error}")))?;
    let include_stale = params.include_stale.unwrap_or(false);
    // Dashboard catalog requests should stay cheap. Use the canonical
    // skill_usage table instead of reparsing large transcript JSON on every
    // page load.
    let (metadata_result, usage_result) = tokio::join!(
        load_skill_metadata_pg(pool),
        collect_skill_usage_summary_pg(pool, None, UsageScope::Overall),
    );
    let catalog = overall_rows(
        &mut metadata_result?,
        usage_result?,
        &disk_skill_ids,
        include_stale,
        true,
    )
    .into_iter()
    .map(SkillCatalogEntry::from)
    .collect();
    Ok((
        StatusCode::OK,
        Json(SkillCatalogResponse {
            catalog,
            include_stale,
        }),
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
) -> AppResult<(StatusCode, Json<SkillRankingResponse>)> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let disk_skill_ids = sync_skills_from_disk_pg(pool)
        .await
        .map_err(|error| AppError::database(format!("skill sync failed: {error}")))?;

    let window = params.window.as_deref().unwrap_or("7d");
    let limit = params.limit.unwrap_or(20);
    let include_stale = params.include_stale.unwrap_or(false);
    // Metadata + direct usage summaries don't depend on each other. Keep the
    // dashboard path on SQL aggregates so 30d/90d views don't parse transcript
    // blobs synchronously in the request handler.
    let days = ranking_days(window);
    let (metadata_result, usage_result, by_agent_usage_result) = tokio::join!(
        load_skill_metadata_pg(pool),
        collect_skill_usage_summary_pg(pool, days, UsageScope::Overall),
        collect_skill_usage_summary_pg(pool, days, UsageScope::Agent),
    );
    let mut metadata = metadata_result?;
    let usage = usage_result?;
    let by_agent_usage = by_agent_usage_result?;
    let mut overall = overall_rows(&mut metadata, usage, &disk_skill_ids, include_stale, false);
    overall.truncate(limit.max(0) as usize);

    let mut by_agent = by_agent_usage
        .into_iter()
        .filter_map(|summary| {
            let agent_role_id = summary.agent_id?;
            let agent_name = summary.agent_name.unwrap_or_else(|| agent_role_id.clone());
            Some(SkillRankingByAgentRow {
                agent_role_id,
                agent_name,
                skill: SkillRankingOverallRow::new(
                    &summary.skill_id,
                    metadata.get(&summary.skill_id).cloned(),
                    summary.aggregate,
                    disk_skill_ids.contains(&summary.skill_id),
                ),
            })
        })
        .collect::<Vec<_>>();
    if !include_stale {
        by_agent.retain(|entry| entry.skill.disk_present);
    }
    by_agent.sort_by(|a, b| {
        a.skill
            .compare_usage(&b.skill)
            .then_with(|| a.agent_name.cmp(&b.agent_name))
            .then_with(|| a.skill.skill_name.cmp(&b.skill.skill_name))
    });
    by_agent.truncate(100);
    Ok((
        StatusCode::OK,
        Json(SkillRankingResponse {
            window: window.to_owned(),
            include_stale,
            overall,
            by_agent,
        }),
    ))
}

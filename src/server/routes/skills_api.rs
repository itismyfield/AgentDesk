use axum::extract::{Query, State};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use sqlx::{PgPool, Row};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs,
};

use super::{
    AppState,
    respond::{Reply, ok, require_db_pool},
    skill_usage_analytics::{UsageAggregate, collect_skill_usage_summary_pg},
};
use crate::error::{AppError, AppResult};
use crate::services::chat::prompt::text_trim::skill_description;
use crate::services::skills_manifest_audit::{SkillRootKind, skill_roots};

#[derive(Debug, serde::Serialize)]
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
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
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

        for entry in entries {
            let Ok(entry) = entry else {
                discovery.any_root_errored = true;
                continue;
            };
            let path = entry.path();
            let skill_path = match kind {
                SkillRootKind::MarkdownFile => {
                    (path.extension().and_then(|ext| ext.to_str()) == Some("md")).then_some(path)
                }
                SkillRootKind::Directory
                | SkillRootKind::ManagedDirectory
                | SkillRootKind::CachedDirectory => {
                    crate::services::operator_connectors::skill_file(&path)
                }
            };
            let Some(skill_path) = skill_path else {
                continue;
            };

            let stem = if kind == SkillRootKind::MarkdownFile {
                skill_path.file_stem()
            } else {
                skill_path.parent().and_then(|parent| parent.file_name())
            };
            let Some(id) = stem.and_then(|stem| stem.to_str()) else {
                continue;
            };

            let id = id.to_string();
            if !discovery.seen_ids.insert(id.clone()) {
                continue;
            }

            let description = fs::read_to_string(&skill_path)
                .ok()
                .map(|content| skill_description(&content))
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

#[derive(Debug, Clone)]
struct SkillMetadata {
    name: String,
    description: String,
}

pub(super) async fn sync_skills_from_disk_pg(
    pool: &PgPool,
) -> Result<HashSet<String>, sqlx::Error> {
    let discovery = discover_skills_from_disk();
    sqlx::query(
        "WITH disk AS (
             SELECT * FROM jsonb_to_recordset($1) AS d(
                 id text, description text, source_path text, updated_at timestamptz)
         ), pruned AS (
             UPDATE skills SET deleted_at = $2
             WHERE $3 AND deleted_at IS NULL
               AND NOT EXISTS (SELECT FROM disk WHERE disk.id = skills.id)
         )
         INSERT INTO skills (id, name, description, source_path, updated_at)
         SELECT d.id, d.id, d.description, d.source_path, d.updated_at
         FROM disk d LEFT JOIN skills s ON s.id = d.id
         WHERE s.id IS NULL OR s.deleted_at IS NOT NULL OR
               (s.name, s.description, s.source_path, s.updated_at)
               IS DISTINCT FROM (d.id, d.description, d.source_path, d.updated_at)
         ORDER BY d.id
         ON CONFLICT(id) DO UPDATE SET
             name = EXCLUDED.name, description = EXCLUDED.description,
             source_path = EXCLUDED.source_path, updated_at = EXCLUDED.updated_at,
             deleted_at = NULL
         WHERE skills.deleted_at IS NOT NULL OR
               (skills.name, skills.description, skills.source_path, skills.updated_at)
               IS DISTINCT FROM (EXCLUDED.name, EXCLUDED.description, EXCLUDED.source_path, EXCLUDED.updated_at)",
    )
    .bind(sqlx::types::Json(discovery.skills))
    .bind(Utc::now().timestamp())
    .bind(!discovery.any_root_errored)
    .execute(pool)
    .await?;
    Ok(discovery.seen_ids)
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

async fn skill_rows(
    pool: &PgPool,
    ranking_window: Option<&str>,
    include_stale: bool,
) -> AppResult<(Vec<SkillRankingOverallRow>, Vec<SkillRankingByAgentRow>)> {
    let disk_skill_ids = sync_skills_from_disk_pg(pool)
        .await
        .map_err(|error| AppError::database(format!("skill sync failed: {error}")))?;
    let catalog = ranking_window.is_none();
    let days = match ranking_window {
        Some("30d") => Some(30),
        Some("90d") => Some(90),
        None | Some("all") => None,
        _ => Some(7),
    };
    let (metadata, usage) = tokio::join!(
        load_skill_metadata_pg(pool),
        collect_skill_usage_summary_pg(pool, days, !catalog),
    );
    let mut metadata = metadata?;
    let usage = usage?;
    let mut totals = usage.overall;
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
    let usage_row = |id: &str, aggregate| {
        SkillRankingOverallRow::new(
            id,
            metadata.get(id).cloned(),
            aggregate,
            !catalog && disk_skill_ids.contains(id),
        )
    };
    rows.extend(
        totals
            .into_iter()
            .map(|(id, aggregate)| usage_row(&id, aggregate)),
    );
    if !include_stale {
        rows.retain(|entry| entry.disk_present);
    }
    rows.sort_by(SkillRankingOverallRow::compare_overall);
    if catalog {
        return Ok((rows, Vec::new()));
    }

    let mut by_agent = usage
        .by_agent
        .into_iter()
        .map(
            |((skill_id, agent_role_id, agent_name), aggregate)| SkillRankingByAgentRow {
                agent_role_id,
                agent_name,
                skill: usage_row(&skill_id, aggregate),
            },
        )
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
    Ok((rows, by_agent))
}

pub async fn catalog(
    State(state): State<AppState>,
    Query(params): Query<SkillCatalogQuery>,
) -> AppResult<Reply<SkillCatalogResponse>> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let include_stale = params.include_stale.unwrap_or(false);
    let (rows, _) = skill_rows(pool, None, include_stale).await?;
    Ok(ok(SkillCatalogResponse {
        catalog: rows.into_iter().map(SkillCatalogEntry::from).collect(),
        include_stale,
    }))
}

#[derive(Debug, Default, Deserialize)]
pub struct RankingQuery {
    window: Option<String>,
    limit: Option<i64>,
    include_stale: Option<bool>,
}

pub async fn ranking(
    State(state): State<AppState>,
    Query(params): Query<RankingQuery>,
) -> AppResult<Reply<SkillRankingResponse>> {
    let pool = require_db_pool(state.pg_pool_ref())?;
    let window = params.window.as_deref().unwrap_or("7d");
    let include_stale = params.include_stale.unwrap_or(false);
    let (mut overall, by_agent) = skill_rows(pool, Some(window), include_stale).await?;
    overall.truncate(params.limit.unwrap_or(20).max(0) as usize);
    Ok(ok(SkillRankingResponse {
        window: window.to_owned(),
        include_stale,
        overall,
        by_agent,
    }))
}

use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::error::{ProjectError, Result};
use super::events::{Place, record};
use super::{Project, claim_issue, conflict, find, invalid, lock, missing, named};
use crate::domain::pipeline::{Condition, Criterion, ItemInput, ItemStatus, Priority, Spec};
use crate::utils::dag::{self, DagError};

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemRecord"))]
pub struct Item {
    pub uid: Uuid,
    pub project_id: String,
    pub id: String,
    pub title: String,
    #[serde(flatten)]
    pub spec: Spec,
    pub repo: Option<String>,
    pub issue_number: Option<i64>,
    pub closes_issue: bool,
    pub priority: Option<Priority>,
    pub roi: Option<i16>,
    pub level: Option<String>,
    pub status: ItemStatus,
    pub status_reason: Option<Value>,
    pub pipeline_revision_id: Option<Uuid>,
    pub pinned_spec: Option<Spec>,
    pub cap_usd: Option<f64>,
    pub pending_parent: Option<Value>,
    pub eval: Option<Value>,
    pub released_at: Option<DateTime<Utc>>,
    pub board_stage: String,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub hold_condition: Option<Condition>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub hold_text: Option<String>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub hold_reason: Option<String>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub pr_url: Option<String>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub pr_state: Option<String>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub pr_from_stage: bool,
    pub revision: i64,
}

impl Item {
    pub(super) fn goal_report<'a>(&self, report: &'a Value) -> Result<&'a Value> {
        if let Some(eval) = &self.eval
            && let Some(name) = eval["goal"]["goal"]["measure"].as_str()
            && report["status"] != "pending"
            && (report["status"] != "ok" || !report["measures"][name].is_number())
        {
            return Err(invalid(
                "goal_measure_missing",
                "도구가 목표 숫자를 돌려주지 않았어요.",
            ));
        }
        Ok(report)
    }

    pub(super) fn issue_changed(&self) -> Result<bool> {
        let (Some(old), Some(_)) = (&self.pinned_spec, self.issue_number) else {
            return Ok(false);
        };
        let new = &self.spec;
        if old.input["landing_metrics"] != new.input["landing_metrics"] {
            return Ok(true);
        }
        if old.body == new.body {
            return Ok(old.acceptance != new.acceptance);
        }
        static PATTERNS: LazyLock<Result<(Regex, Regex), regex::Error>> = LazyLock::new(|| {
            let progress = Regex::new(r"^(?:완료 기준|진행) [0-9]+개 중 [0-9]+개 끝남$")?;
            let checkbox = Regex::new(r"(?m)^([ \t]*(?:[-*+] )?)\[([ xX])\]")?;
            Ok((progress, checkbox))
        });
        let (progress, checkbox) = PATTERNS
            .as_ref()
            .map_err(|error| invalid("issue_pattern_invalid", error.to_string()))?;
        let body = |text: &str| {
            let lines = text.lines().filter(|line| !progress.is_match(line.trim()));
            checkbox
                .replace_all(&lines.collect::<Vec<_>>().join("\n"), "${1}[ ]")
                .into_owned()
        };
        if body(&old.body) != body(&new.body) {
            return Ok(true);
        }
        let checks = checkbox.captures_iter(&old.body);
        let toggled: Vec<_> = checks
            .zip(checkbox.captures_iter(&new.body))
            .enumerate()
            .filter(|(_, (a, b))| (&a[2] == " ") != (&b[2] == " "))
            .map(|(i, _)| format!("dod-{}", i + 1))
            .collect();
        let (before, after) = (&old.acceptance, &new.acceptance);
        let keep = |rule: &&Criterion| {
            let same = |other: &Criterion| other.id == rule.id;
            !toggled.contains(&rule.id) || before.iter().any(same) && after.iter().any(same)
        };
        Ok(before.iter().filter(keep).ne(after.iter().filter(keep)))
    }

    pub fn at(&self) -> Place<'_> {
        Place {
            project: &self.project_id,
            item: Some(self.uid),
            run: None,
        }
    }

    pub fn closed(&self) -> bool {
        let reason = self.status_reason.as_ref();
        self.status == ItemStatus::Done && reason.is_some_and(|by| !by["closed"].is_null())
    }

    pub fn over(&self) -> bool {
        self.status == ItemStatus::Cancelled || self.closed()
    }
}

macro_rules! columns {
    () => {
        "uid, project_id, id, title, body, acceptance, input, skip, repo, issue_number,
         closes_issue, priority, roi, level, status, status_reason, pipeline_revision_id,
         pinned_spec, cap_usd, pending_parent, eval, released_at, board_stage, revision"
    };
}

async fn insert(conn: &mut PgConnection, item: &Item, sub_issue: bool) -> Result<()> {
    sqlx::query(concat!(
        "INSERT INTO project_items (",
        columns!(),
        ", sub_issue) SELECT ",
        columns!(),
        ", $2 FROM jsonb_populate_record(NULL::project_items, $1)"
    ))
    .bind(Json(item))
    .bind(sub_issue)
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn write(conn: &mut PgConnection, item: &Item) -> Result<()> {
    sqlx::query(concat!(
        "UPDATE project_items SET (",
        columns!(),
        ") = (SELECT ",
        columns!(),
        " FROM jsonb_populate_record(NULL::project_items, $1)) WHERE uid = ($1->>'uid')::UUID"
    ))
    .bind(Json(item))
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn land(
    conn: &mut PgConnection,
    uid: Uuid,
    (url, number): (&str, i64),
) -> Result<()> {
    sqlx::query(
        "UPDATE project_items
         SET pr_url = $2, pr_number = $3, pr_from_stage = true,
             pr_state = CASE WHEN pr_url = $2 THEN pr_state END
         WHERE uid = $1",
    )
    .bind(uid)
    .bind(url)
    .bind(number)
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn claim(
    conn: &mut PgConnection,
    item: &mut Item,
    before: Option<&Item>,
) -> Result<()> {
    item.repo = item.repo.take().map(|repo| repo.to_lowercase());
    let place = |by: &Item| (by.repo.clone(), by.issue_number, by.closes_issue);
    let (Some(repo), Some(number), true) = place(item) else {
        return Ok(());
    };
    if before.map(place) == Some(place(item)) {
        return Ok(());
    }
    claim_issue(conn, (&repo, number), None, Some(item.uid)).await
}

pub async fn uid(conn: &mut PgConnection, project: &str, id: &str) -> Result<Uuid> {
    let uid = sqlx::query_scalar("SELECT uid FROM project_items WHERE project_id = $1 AND id = $2");
    let uid = uid.bind(project).bind(id).fetch_optional(conn).await?;
    uid.ok_or_else(|| missing("item", id))
}

pub(super) async fn locked(
    conn: &mut PgConnection,
    project: &str,
    uids: &[Uuid],
) -> Result<Vec<Item>> {
    let rows: Vec<Json<Item>> = sqlx::query_scalar(
        "SELECT to_jsonb(i) FROM project_items i
         WHERE project_id = $1 AND uid = ANY($2) ORDER BY uid FOR UPDATE",
    )
    .bind(project)
    .bind(uids)
    .fetch_all(conn)
    .await?;
    if rows.len() < uids.len() {
        let moved = "일감이 다른 프로젝트로 옮겨졌습니다. 다시 읽으세요.";
        return Err(conflict("item_moved", moved));
    }
    Ok(rows.into_iter().map(|row| row.0).collect())
}

pub(super) async fn edges(
    conn: &mut PgConnection,
    project: &str,
) -> Result<HashMap<String, Vec<String>>> {
    let rows: Vec<(String, Vec<String>)> = sqlx::query_as(
        "SELECT i.id, COALESCE(array_agg(d.id ORDER BY d.id) FILTER (WHERE d.id IS NOT NULL), '{}')
         FROM project_items i LEFT JOIN project_item_deps e ON e.item_uid = i.uid
         LEFT JOIN project_items d ON d.uid = e.depends_on_uid
         WHERE i.project_id = $1 GROUP BY i.id",
    )
    .bind(project)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().collect())
}

pub(super) fn acyclic(edges: &HashMap<String, Vec<String>>) -> Result<()> {
    let ids = edges.keys().enumerate();
    let ids = ids.map(|(index, id)| (&**id, index)).collect();
    let nodes = edges.iter().map(|(id, needs)| (&**id, &**needs));
    dag::validate_dependencies(&ids, nodes).map_err(|error| match error {
        DagError::Cycle(path) => {
            let refused = invalid("dependency_cycle", "앞선 일감이 서로를 기다려요.");
            refused.with_context("path", path)
        }
        DagError::MissingDependency { dependency, .. } => unknown(&dependency),
        DagError::RepeatedDependency { dependency, .. } | DagError::DuplicateNode(dependency) => {
            let refused = invalid("dependency_repeated", "같은 앞선 일감을 두 번 적었어요.");
            refused.with_context("dependency", dependency)
        }
    })
}

fn unknown(dependency: &str) -> ProjectError {
    let refused = invalid("dependency_not_found", "앞선 일감으로 적은 일감이 없어요.");
    refused.with_context("dependency", dependency)
}

async fn elsewhere(
    conn: &mut PgConnection,
    item: &Item,
    stored: bool,
    dependency: &str,
) -> Result<ProjectError> {
    let found: Option<(String, String)> = sqlx::query_as(
        "SELECT project_id, title FROM project_items WHERE id = $1 ORDER BY project_id LIMIT 1",
    )
    .bind(dependency)
    .fetch_optional(conn)
    .await?;
    let Some((project, title)) = found else {
        return Ok(unknown(dependency));
    };
    let (from, id) = (&item.project_id, &item.id);
    let (hint, request) = match stored {
        true => (
            "move",
            json!({
                "method": "POST", "path": format!("/api/projects/{from}/items/{id}/move"),
                "body": {"to_project": project, "with": [], "dry_run": true},
            }),
        ),
        false => (
            "create",
            json!({"method": "POST", "path": format!("/api/projects/{project}/items")}),
        ),
    };
    let message =
        "다른 일감의 결과가 필요하면 같은 프로젝트에 둡니다. 아래 요청으로 먼저 옮기세요.";
    let refused = invalid("dependency_in_other_project", message)
        .with_context("item", id)
        .with_context(
            "dependency",
            json!({"project_id": project, "item_id": dependency, "title": title}),
        );
    Ok(refused.with_context(hint, request))
}

pub(super) async fn depend(
    conn: &mut PgConnection,
    item: &Item,
    stored: bool,
    needs: &[String],
) -> Result<()> {
    let mut graph = edges(conn, &item.project_id).await?;
    if let Some(other) = needs.iter().find(|need| !graph.contains_key(*need)) {
        return Err(elsewhere(conn, item, stored, other).await?);
    }
    graph.insert(item.id.clone(), needs.to_vec());
    acyclic(&graph)?;
    sqlx::query("DELETE FROM project_item_deps WHERE item_uid = $1")
        .bind(item.uid)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO project_item_deps (project_id, item_uid, depends_on_uid)
         SELECT project_id, $2, uid FROM project_items WHERE project_id = $1 AND id = ANY($3)",
    )
    .bind(&item.project_id)
    .bind(item.uid)
    .bind(needs)
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn refresh(conn: &mut PgConnection, uids: &[Uuid], actor: &str) -> Result<()> {
    sqlx::query("SELECT 1 FROM project_items WHERE uid = ANY($1) ORDER BY uid FOR UPDATE")
        .bind(uids)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "WITH judged AS (
             SELECT i.uid,
                 CASE WHEN jsonb_array_length(i.acceptance) = 0 OR i.priority IS NULL THEN 'draft'
                      WHEN b.ids IS NOT NULL THEN 'waiting' ELSE 'ready' END AS status,
                 CASE WHEN b.ids IS NOT NULL
                      THEN jsonb_build_object('blocked_by', b.ids) END AS reason
             FROM project_items i CROSS JOIN LATERAL (
                 SELECT jsonb_agg(d.id ORDER BY d.id) AS ids
                 FROM project_item_deps e JOIN project_items d ON d.uid = e.depends_on_uid
                 WHERE e.item_uid = i.uid AND d.released_at IS NULL) b
             WHERE i.uid = ANY($1)),
         changed AS (
             UPDATE project_items i SET status = j.status, status_reason = j.reason,
                 stage_entered_at = CASE WHEN i.status <> j.status AND i.hold_reason IS NULL
                     THEN NOW() ELSE i.stage_entered_at END
             FROM judged j
             WHERE i.uid = j.uid AND i.status IN ('draft', 'waiting', 'ready')
               AND (i.status, NULLIF(i.status_reason - 'waiting', '{}'::jsonb))
                   IS DISTINCT FROM (j.status, j.reason)
             RETURNING i.project_id, i.uid, i.status, i.status_reason)
         INSERT INTO project_events (project_id, item_uid, kind, actor, payload)
         SELECT project_id, uid, 'item_status', $2,
                jsonb_build_object('status', status, 'reason', status_reason)
         FROM changed",
    )
    .bind(uids)
    .bind(actor)
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn followers(conn: &mut PgConnection, uid: Uuid) -> Result<Vec<Uuid>> {
    let rows =
        sqlx::query_scalar("SELECT item_uid FROM project_item_deps WHERE depends_on_uid = $1");
    Ok(rows.bind(uid).fetch_all(conn).await?)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemChild"))]
pub struct Child {
    pub id: String,
    pub title: String,
    pub status: ItemStatus,
    pub board_stage: String,
    pub depends_on: Vec<String>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub(super) acceptance: Vec<Criterion>,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub(super) released: bool,
    #[serde(skip_serializing)]
    #[cfg_attr(feature = "dashboard-ts", ts(skip))]
    pub(super) new_files: Value,
}

pub(super) async fn children(
    conn: &mut PgConnection,
    project: &str,
    ids: &BTreeSet<&str>,
) -> Result<Vec<Child>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Json<Child>> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id', c.id, 'title', c.title, 'status', c.status,
             'board_stage', c.board_stage, 'released', c.released_at IS NOT NULL,
             'acceptance', COALESCE(c.pinned_spec->'acceptance', c.acceptance),
             'new_files', COALESCE(c.pinned_spec->'input', c.input)->'new_files',
             'depends_on', COALESCE((SELECT jsonb_agg(d.id ORDER BY d.id)
                 FROM project_item_deps e JOIN project_items d ON d.uid = e.depends_on_uid
                 WHERE e.item_uid = c.uid), '[]'))
         FROM project_items c WHERE c.project_id = $1 AND c.id = ANY($2) ORDER BY c.item_seq",
    )
    .bind(project)
    .bind(Vec::from_iter(ids))
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().map(|row| row.0).collect())
}

pub fn missing_results(input: &Value) -> Vec<String> {
    let needs = input["depends_on"].as_array().into_iter().flatten();
    let told = |id: &&str| {
        let result = input["required_results"][*id].as_str();
        result.is_some_and(|text| !text.trim().is_empty())
    };
    let missing = needs.filter_map(Value::as_str).filter(|id| !told(id));
    missing
        .map(|id| format!("먼저 받아야 하는 결과를 required_results.{id}에 적으세요."))
        .collect()
}

pub(super) fn file_path(path: &str) -> bool {
    let odd = |c: char| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '[' | ']');
    let here = |part: &str| part.is_empty() || part == "." || part == "..";
    !path.split('/').any(here) && !path.chars().any(odd)
}

pub fn target_files(input: &Value) -> Result<Option<Vec<String>>> {
    let Some(value) = input.get("target_files") else {
        return Ok(None);
    };
    let bad = || {
        invalid(
            "item_target_files_invalid",
            "target_files에는 저장소 상대 파일 경로를 적으세요.",
        )
    };
    let list = value
        .as_array()
        .filter(|list| !list.is_empty())
        .ok_or_else(bad)?;
    let mut paths = Vec::new();
    for value in list {
        let path = value.as_str().ok_or_else(bad)?;
        if !file_path(path) {
            return Err(bad());
        }
        paths.push(path.to_lowercase());
    }
    paths.sort();
    paths.dedup();
    Ok(Some(paths))
}

pub(super) async fn valid(
    conn: &mut PgConnection,
    project: &Project,
    input: &ItemInput,
) -> Result<()> {
    named(&input.id)?;
    if let Some(lane) = input.input.get("lane")
        && (lane["key"].as_str() != Some(input.id.as_str())
            || !matches!(lane["role"].as_str(), Some("impl" | "repair" | "review"))
            || !matches!(lane["provider"].as_str(), Some("claude" | "codex"))
            || !lane["head"].as_str().is_some_and(|head| {
                head.len() == 40 && head.bytes().all(|b| b.is_ascii_hexdigit())
            })
            || input.body.trim().is_empty()
            || input.repo.as_ref().or(project.repo.as_ref()).is_none())
    {
        return Err(invalid(
            "lane_invalid",
            "레인 키, 역할, 제공자, 지시서와 저장소를 확인하세요.",
        ));
    }
    if target_files(&Value::Object(input.input.clone()))?.is_some()
        && input.repo.as_ref().or(project.repo.as_ref()).is_none()
    {
        return Err(invalid(
            "item_repo_required",
            "파일 범위에는 저장소도 필요합니다.",
        ));
    }
    if input.title.trim().is_empty() {
        return Err(invalid("item_invalid", "제목이 있어야 합니다."));
    }
    let mut ids: Vec<_> = input.acceptance.iter().map(|rule| &rule.id).collect();
    ids.sort();
    if ids.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(invalid("item_invalid", "완료 기준의 ID가 겹칩니다."));
    }
    if input.closes_issue && (input.repo.is_none() || input.issue_number.is_none()) {
        return Err(invalid(
            "item_invalid",
            "닫을 이슈의 저장소와 번호가 있어야 합니다.",
        ));
    }
    if input.skip.is_empty() {
        return Ok(());
    }
    let current = project.definition(conn).await?;
    let optional = |id: &&String| {
        !current
            .stage(id)
            .is_some_and(|stage| stage.optional() && !current.screen_locked(stage))
    };
    match input.skip.iter().find(optional) {
        Some(stage) => Err(invalid("stage_not_optional", stage)),
        None => Ok(()),
    }
}

pub async fn create(pool: &PgPool, project: &str, input: ItemInput, actor: &str) -> Result<Item> {
    let mut tx = pool.begin().await?;
    let project = lock(&mut tx, project).await?;
    project.edit_at(&mut tx, false).await?;
    let item = add(&mut tx, &project, input, actor, false).await?;
    tx.commit().await?;
    Ok(item)
}

pub async fn add(
    conn: &mut PgConnection,
    project: &Project,
    input: ItemInput,
    actor: &str,
    sub_issue: bool,
) -> Result<Item> {
    valid(conn, project, &input).await?;
    let written = json!(input);
    let mut item = Item {
        uid: Uuid::new_v4(),
        project_id: project.id.clone(),
        id: input.id,
        title: input.title,
        spec: Spec {
            body: input.body,
            acceptance: input.acceptance,
            input: Value::Object(input.input),
            skip: input.skip,
        },
        repo: input.repo.or_else(|| project.repo.clone()),
        issue_number: input.issue_number,
        closes_issue: input.closes_issue,
        priority: input.priority,
        roi: input.roi,
        level: input.level,
        revision: 1,
        ..Item::default()
    };
    let waiting = match input.waiting {
        Some(mut hold) => {
            super::hold::normalize_hold(&mut hold)?;
            let Some(Condition::IssueClosed { repo, issue_number }) = &hold.condition else {
                return Err(invalid(
                    "waiting_condition_invalid",
                    "생성할 때는 issue_closed 조건을 적으세요. 다른 대기는 item wait에서 설정하세요.",
                ));
            };
            super::hold::issue_progress(conn, repo, *issue_number)
                .await?
                .needs_hold()?
                .then_some(hold)
        }
        None => None,
    };
    claim(conn, &mut item, None).await?;
    insert(conn, &item, sub_issue).await?;
    depend(conn, &item, false, &input.depends_on).await?;
    record(conn, item.at(), "item_created", actor, written).await?;
    if let Some(hold) = waiting {
        super::hold::write_hold(conn, item.at(), json!({"from":null,"to":hold}), actor).await?;
    }
    refresh(conn, &[item.uid], actor).await?;
    let mut items = locked(conn, &item.project_id, &[item.uid]).await?;
    Ok(items.remove(0))
}

pub async fn all(conn: &mut PgConnection, project: &str, id: Option<&str>) -> Result<Vec<Item>> {
    find(conn, project).await?;
    let rows: Vec<Json<Item>> = sqlx::query_scalar(
        "SELECT to_jsonb(i) FROM project_items i
         WHERE project_id = $1 AND CASE WHEN $2::TEXT IS NULL THEN eval IS NULL ELSE id = $2 END
         ORDER BY priority NULLS LAST, roi DESC NULLS LAST, id",
    )
    .bind(project)
    .bind(id)
    .fetch_all(conn)
    .await?;
    match id.filter(|_| rows.is_empty()) {
        Some(id) => Err(missing("item", id)),
        None => Ok(rows.into_iter().map(|row| row.0).collect()),
    }
}

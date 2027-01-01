use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Error, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::types::Json;
use sqlx::{Acquire, PgConnection, PgPool};
use uuid::Uuid;

use crate::db::campaigns::stale::OPEN_ISSUES_REFRESHED_AT_KEY;
use crate::db::projects::control;
use crate::db::projects::items::{self, Item};
use crate::db::projects::{Cause, Project, ProjectError, Workspaces, pipelines, runs, split};
use crate::domain::pipeline::{Action, Criterion, ItemInput, ItemStatus, Priority, Stage};
use crate::github::{GitHubAdapter, issue_format};
use crate::utils::github_links::pull_request;

const ACTOR: &str = "github-sync";
const CLOSED: &str = "GitHub 이슈가 닫혔습니다.";
const REOPENED: &str = "GitHub 이슈가 다시 열렸습니다.";
const UNLISTED: &str = "다시 열린 이슈에 남은 완료 기준이 없습니다. 이슈의 `## 완료 기준`에 \
    체크하지 않은 기준을 적으면 그 기준으로 다시 시작합니다. 그대로 진행하면 이전 기준으로 다시 확인합니다.";
const OLD_UNLISTED: &str = "다시 열린 이슈에 남은 완료 기준이 없습니다. 이슈의 `## DoD`에 \
    체크하지 않은 기준을 적으면 그 기준으로 다시 시작합니다. 그대로 진행하면 이전 기준으로 다시 확인합니다.";
const CALL_LIMIT: Duration = Duration::from_secs(30);
const WITH_REOPENING: TimeDelta = TimeDelta::seconds(60);
const CHILDREN: &str = "query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) { issue(number: $number) { title state
  subIssues(first: 50, after: $after) { pageInfo { hasNextPage endCursor } nodes {
    number title body state stateReason repository { nameWithOwner } labels(first: 50) { nodes { name } }
    assignees(first: 10) { nodes { login } }
    closedByPullRequestsReferences(first: 10, includeClosedPrs: true) { nodes { url state } }
    mentions: timelineItems(itemTypes: [CROSS_REFERENCED_EVENT], last: 20) { nodes {
      ... on CrossReferencedEvent { source { ... on PullRequest { url state } } } } }
    comments(last: 20) { ...ReworkComments }
    timelineItems(itemTypes: [CLOSED_EVENT, REOPENED_EVENT], last: 1) { nodes { __typename
      ... on ClosedEvent { createdAt closer { __typename } } ... on ReopenedEvent { createdAt } } }
  } } } } }";
const EARLIER_COMMENTS: &str =
    "query($owner: String!, $name: String!, $number: Int!, $before: String!) {
  repository(owner: $owner, name: $name) { issue(number: $number) {
    comments(last: 20, before: $before) { ...ReworkComments }
  } } }";
const COMMENT_FIELDS: &str = "fragment ReworkComments on IssueCommentConnection {
  pageInfo { hasPreviousPage startCursor }
  nodes { createdAt body authorAssociation author { __typename login } }
}";
const ELSEWHERE: &str = "issue_in_other_project";
const LEAVE: &str = "WITH gone AS (
    SELECT i.uid, i.id, i.pipeline_revision_id IS NOT NULL
           OR EXISTS (SELECT 1 FROM stage_runs r WHERE r.item_uid = i.uid)
           OR EXISTS (SELECT 1 FROM project_item_deps d WHERE i.uid IN (d.item_uid, d.depends_on_uid))
           AS kept
    FROM project_items i
    WHERE i.project_id = $1 AND i.sub_issue AND NOT EXISTS (
        SELECT 1 FROM jsonb_to_recordset($2) AS c(repo TEXT, number BIGINT)
        WHERE c.repo = i.repo AND c.number = i.issue_number)
    FOR UPDATE),
  kept AS (
    UPDATE project_items i SET sub_issue = false
    FROM gone WHERE i.uid = gone.uid AND gone.kept),
  removed AS (DELETE FROM project_items i USING gone WHERE i.uid = gone.uid AND NOT gone.kept)
  INSERT INTO project_events (project_id, item_uid, kind, actor, payload)
  SELECT $1, uid, 'sub_issue_left', $3, jsonb_build_object('id', id, 'removed', NOT kept) FROM gone";
const OBSERVE: &str = "WITH child AS (
    SELECT * FROM jsonb_to_recordset($2) AS c(repo TEXT, number BIGINT, title TEXT, state TEXT,
        labels TEXT[], assignees TEXT[], pr_url TEXT, pr_number BIGINT, pr_state TEXT)),
  seen AS (
    SELECT i.uid, COALESCE(c.title, o.title, i.issue_title) AS title,
           COALESCE(c.state, CASE WHEN o.issue_number IS NOT NULL THEN 'open'
                WHEN k.scope_key IS NOT NULL AND i.issue_state = 'open' THEN 'closed'
                ELSE i.issue_state END) AS state,
           COALESCE(c.labels, o.labels, i.labels) AS labels,
           COALESCE(c.assignees, i.assignees) AS assignees,
           CASE WHEN c.number IS NULL OR i.pr_from_stage THEN i.pr_url ELSE c.pr_url END AS pr_url,
           CASE WHEN c.number IS NULL OR i.pr_from_stage THEN i.pr_number ELSE c.pr_number END AS pr_number,
           CASE WHEN c.number IS NOT NULL AND NOT i.pr_from_stage THEN c.pr_state
                WHEN $4::jsonb ? i.pr_url THEN $4 ->> i.pr_url ELSE i.pr_state END AS pr_state,
           i.pr_state AS was, i.pipeline_revision_id IS NOT NULL AS begun
    FROM project_items i LEFT JOIN child c ON c.repo = i.repo AND c.number = i.issue_number
    LEFT JOIN kv_meta k ON k.setting_name = $3 AND k.scope_key = i.repo
    LEFT JOIN github_open_issues o ON k.scope_key IS NOT NULL AND o.repo_id = i.repo AND o.issue_number = i.issue_number
    WHERE i.project_id = $1 AND i.eval IS NULL),
  observed AS (
  UPDATE project_items i
  SET (issue_title, issue_state, labels, assignees, pr_url, pr_number, pr_state, revision) =
      (s.title, s.state, s.labels, s.assignees, s.pr_url, s.pr_number, s.pr_state, i.revision + 1)
  FROM seen s WHERE i.uid = s.uid AND
      (i.issue_title, i.issue_state, i.labels, i.assignees, i.pr_url, i.pr_state)
      IS DISTINCT FROM
      (s.title, s.state, s.labels, s.assignees, s.pr_url, s.pr_state)
  RETURNING i.uid, i.pr_url, i.pr_state, s.was, s.begun)
  INSERT INTO project_events (project_id, item_uid, kind, actor, payload)
  SELECT $1, uid, 'item_merged', $5, jsonb_build_object('url', pr_url) FROM observed
  WHERE pr_state = 'merged' AND was IS DISTINCT FROM 'merged' AND (was IS NOT NULL OR begun)";
const LISTED: &str = "SELECT COALESCE((
    SELECT actor = $2 OR NOT COALESCE(payload #> '{changes,input}', payload -> 'input', '{}') ? 'target_files'
    FROM project_events WHERE item_uid = $1
        AND (kind = 'item_created' OR kind = 'item_changed' AND actor <> $2 AND payload -> 'changes' ? 'input')
    ORDER BY seq DESC LIMIT 1), false)";
const PARENT: &str = "query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) { issue(number: $number) { id parent { id number } } } }";
const ADOPT: &str = "mutation($parent: ID!, $child: ID!) {
  addSubIssue(input: {issueId: $parent, subIssueId: $child, replaceParent: true}) { issue { id } } }";
const RELEASE: &str = "mutation($parent: ID!, $child: ID!) {
  removeSubIssue(input: {issueId: $parent, subIssueId: $child}) { issue { id } } }";

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T, Info = Value> {
    page_info: Info,
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Previous {
    has_previous_page: bool,
    start_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Child {
    number: i64,
    title: String,
    body: String,
    #[serde(skip)]
    acceptance: Option<Vec<Criterion>>,
    state: String,
    state_reason: Option<String>,
    repository: Value,
    labels: Nodes<Value>,
    assignees: Nodes<Value>,
    closed_by_pull_requests_references: Nodes<Value>,
    mentions: Nodes<Value>,
    comments: Page<Event, Previous>,
    timeline_items: Nodes<Event>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    #[serde(rename = "__typename", default)]
    kind: String,
    created_at: DateTime<Utc>,
    #[serde(default)]
    body: String,
    closer: Option<Value>,
    author_association: Option<String>,
    author: Option<Value>,
}

impl Event {
    fn trusted_author(&self) -> bool {
        let Some(author) = &self.author else {
            return false;
        };
        let Some(login) = author["login"].as_str().filter(|login| !login.is_empty()) else {
            return false;
        };
        let kind = author["__typename"].as_str();
        let associated = matches!(
            self.author_association.as_deref(),
            Some("OWNER" | "MEMBER" | "COLLABORATOR")
        );
        (kind == Some("Bot") && login == "github-actions")
            || associated
                && matches!(
                    kind,
                    Some("User" | "Bot" | "Organization" | "EnterpriseUserAccount" | "Mannequin")
                )
    }
}

impl Child {
    fn landing_metrics(&self) -> Option<Value> {
        let has = |name: &str| self.labels.nodes.iter().any(|label| label["name"] == name);
        let mut metrics = Vec::new();
        if has("measure:speed") {
            metrics.push("latency_ms");
        }
        if has("measure:memory") {
            metrics.push("memory_bytes");
        }
        (!metrics.is_empty() || has("measure:none")).then(|| json!(metrics))
    }

    fn priority(&self) -> Option<Priority> {
        self.labels
            .nodes
            .iter()
            .find_map(|label| match label["name"].as_str() {
                Some("priority:P0") => Some(Priority::Now),
                Some("priority:P1") => Some(Priority::Normal),
                Some("priority:P2") => Some(Priority::Later),
                _ => None,
            })
    }

    fn repo(&self) -> String {
        let repo = self.repository["nameWithOwner"].as_str();
        repo.unwrap_or_default().to_lowercase()
    }

    fn completed(&self) -> bool {
        self.state_reason
            .as_deref()
            .is_none_or(|by| by == "COMPLETED")
    }

    fn observed(&self) -> Value {
        let repo = self.repo();
        let sorted = |nodes: &Nodes<Value>, field: &str| {
            let names = nodes.nodes.iter().filter_map(|by| by[field].as_str());
            BTreeSet::from_iter(names.map(str::to_owned))
        };
        let rank = |by: &Value| {
            let (url, number) = pull_request(by["url"].as_str()?, &repo)?;
            let state = by["state"].as_str()?.to_lowercase();
            let place = ["open", "merged", "closed"]
                .iter()
                .position(|by| *by == state)?;
            Some((place, -number, url, state))
        };
        let closing = self.closed_by_pull_requests_references.nodes.iter();
        let mentions = self.mentions.nodes.iter().map(|by| &by["source"]);
        let pull = closing
            .filter_map(rank)
            .min()
            .or_else(|| mentions.filter_map(rank).min());
        json!({
            "repo": repo, "number": self.number, "title": self.title,
            "state": self.state.to_lowercase(), "labels": sorted(&self.labels, "name"),
            "assignees": sorted(&self.assignees, "login"),
            "pr_url": pull.as_ref().map(|by| &by.2), "pr_number": pull.as_ref().map(|by| -by.1),
            "pr_state": pull.as_ref().map(|by| &by.3),
        })
    }

    fn trusted_since(&self, since: DateTime<Utc>) -> Option<&Event> {
        self.comments.nodes.iter().rev().find(|by| {
            by.created_at >= since
                && by.trusted_author()
                && !issue_format::progress_comment(&by.body)
        })
    }

    async fn read_reopening(&mut self, adapter: &dyn GitHubAdapter, query: &str) -> Result<()> {
        let Some(reopened) = self
            .changed("ReopenedEvent")
            .filter(|_| self.state == "OPEN")
        else {
            return Ok(());
        };
        let since = reopened.created_at - WITH_REOPENING;
        let mut seen = BTreeSet::new();
        loop {
            let page = &self.comments;
            let before = match page
                .page_info
                .start_cursor
                .as_deref()
                .filter(|id| !id.trim().is_empty())
            {
                None if page.nodes.is_empty() && !page.page_info.has_previous_page => return Ok(()),
                None => bail!("sub-issue comment page has no start cursor"),
                Some(id) if !seen.insert(id.to_owned()) => {
                    bail!("sub-issue comment page repeats a cursor")
                }
                Some(id) => id,
            };
            if !page.page_info.has_previous_page
                || self.trusted_since(since).is_some()
                || page.nodes.first().is_some_and(|by| by.created_at < since)
            {
                return Ok(());
            }
            let cursor = Some(("before", before));
            let mut child = issue(adapter, query, &self.repo(), self.number, cursor).await?;
            self.comments = serde_json::from_value(child["comments"].take())?;
        }
    }

    fn changed(&self, kind: &str) -> Option<&Event> {
        self.timeline_items.nodes.iter().find(|by| by.kind == kind)
    }
}

pub(super) async fn graphql(
    adapter: &dyn GitHubAdapter,
    query: &str,
    fields: &[(&str, String)],
) -> Result<Value> {
    let mut args = vec!["api".to_owned(), "graphql".to_owned(), "-f".to_owned()];
    args.push(format!("query={query}"));
    for (name, value) in fields {
        let flag = if *name == "number" { "-F" } else { "-f" };
        args.extend([flag.to_owned(), format!("{name}={value}")]);
    }
    let late = "github sub-issue call timed out".to_owned();
    let answer = adapter.run_async(args, CALL_LIMIT, late).await;
    let mut answer: Value = serde_json::from_str(&answer.map_err(Error::msg)?)?;
    match answer.get("errors") {
        Some(errors) => bail!("{errors}"),
        None => Ok(answer["data"].take()),
    }
}

async fn issue(
    adapter: &dyn GitHubAdapter,
    query: &str,
    repo: &str,
    number: i64,
    cursor: Option<(&str, &str)>,
) -> Result<Value> {
    let (owner, name) = repo.split_once('/').unwrap_or_default();
    let mut fields = vec![
        ("owner", owner.to_owned()),
        ("name", name.to_owned()),
        ("number", number.to_string()),
    ];
    fields.extend(cursor.map(|(field, value)| (field, value.to_owned())));
    let mut data = graphql(adapter, query, &fields).await?;
    Ok(data["repository"]["issue"].take())
}

pub(super) struct Umbrella(Value, Vec<Child>);

pub(super) async fn read_project(
    adapter: &dyn GitHubAdapter,
    project: &Project,
) -> Result<Umbrella> {
    let (Some(repo), Some(umbrella)) = (&project.repo, project.umbrella_issue) else {
        return Ok(Umbrella(Value::Null, Vec::new()));
    };
    let mut children = Vec::new();
    let mut after = None;
    let query = format!("{CHILDREN} {COMMENT_FIELDS}");
    let earlier = format!("{EARLIER_COMMENTS} {COMMENT_FIELDS}");
    loop {
        let cursor = after.as_deref().map(|value| ("after", value));
        let mut listed = issue(adapter, &query, repo, umbrella, cursor).await?;
        let page: Page<Child> = serde_json::from_value(listed["subIssues"].take())?;
        for mut child in page.nodes {
            child.read_reopening(adapter, &earlier).await?;
            children.push(child);
        }
        let next = page.page_info["endCursor"].as_str().map(str::to_owned);
        if page.page_info["hasNextPage"] != json!(true) {
            return Ok(Umbrella(listed, children));
        }
        if next.is_none() || next == after {
            bail!("sub-issue page has no next cursor");
        }
        after = next;
    }
}

pub(super) async fn save_project(
    pool: &PgPool,
    workspaces: &Workspaces,
    project: &Project,
    read_at: DateTime<Utc>,
    (Umbrella(umbrella, mut children), pulls): (Umbrella, Value),
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let current: Option<Json<Project>> = sqlx::query_scalar(
        "SELECT to_jsonb(p) FROM projects p WHERE id = $1 AND COALESCE(github_synced_at < $2, true)
         AND (repo, umbrella_issue) IS NOT DISTINCT FROM ($3, $4)
         AND status <> 'archived' AND control <> 'stopping' FOR UPDATE",
    )
    .bind(&project.id)
    .bind(read_at)
    .bind(&project.repo)
    .bind(project.umbrella_issue)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(Json(project)) = current else {
        return Ok(());
    };
    let mut refused = None;
    let mut invalid = Vec::new();
    for child in &mut children {
        child.acceptance = match issue_format::acceptance(&child.body) {
            Ok(criteria) => criteria,
            Err(error) => {
                tracing::warn!(issue=child.number, %error, "sub-issue criteria not synced");
                invalid.push(format!("{}#{} {error}", child.repo(), child.number));
                continue;
            }
        };
        let mut savepoint = tx.begin().await?;
        match follow(&mut savepoint, workspaces, &project, child).await {
            Ok(ours) => {
                savepoint.commit().await?;
                if !ours {
                    refused = Some(ELSEWHERE.to_owned());
                }
            }
            Err(error) => {
                let reason = error
                    .downcast_ref::<ProjectError>()
                    .filter(|error| error.cause == Cause::Conflict)
                    .and_then(|error| error.context.get("reason"))
                    .and_then(Value::as_str);
                if matches!(reason, Some("project_session_live" | "item_files_pinned")) {
                    savepoint.rollback().await?;
                    tracing::warn!(
                        issue = child.number,
                        reason = reason.unwrap_or_default(),
                        "sub-issue change deferred"
                    );
                } else {
                    return Err(error);
                }
            }
        }
    }
    if !invalid.is_empty() {
        if refused.is_some() {
            invalid.push("다른 프로젝트에 속한 서브이슈도 있습니다.".to_owned());
        }
        refused = Some(format!("github_sync_failed:{}", invalid.join("\n")));
    }
    let state = umbrella["state"].as_str().map(str::to_lowercase);
    sqlx::query(
        "UPDATE projects SET umbrella_title = $2, umbrella_state = $3, github_synced_at = $4, github_error = $5
         WHERE id = $1",
    )
    .bind(&project.id)
    .bind(umbrella["title"].as_str())
    .bind(state)
    .bind(read_at)
    .bind(refused)
    .execute(&mut *tx)
    .await?;
    let observed: Vec<_> = children.iter().map(Child::observed).collect();
    if project.umbrella_issue.is_some() {
        sqlx::query(LEAVE)
            .bind(&project.id)
            .bind(Json(&observed))
            .bind(ACTOR)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(OBSERVE)
        .bind(&project.id)
        .bind(Json(&observed))
        .bind(OPEN_ISSUES_REFRESHED_AT_KEY)
        .bind(pulls)
        .bind(ACTOR)
        .execute(&mut *tx)
        .await?;
    runs::refresh_board_stages(&mut tx, workspaces, &project, ACTOR).await?;
    Ok(tx.commit().await?)
}

async fn follow(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    project: &Project,
    child: &Child,
) -> Result<bool> {
    let repo = child.repo();
    let items: Vec<(Json<Item>, bool)> = sqlx::query_as(
        "SELECT to_jsonb(i), i.sub_issue FROM project_items i
         WHERE repo = $1 AND issue_number = $2 AND eval IS NULL ORDER BY uid",
    )
    .bind(&repo)
    .bind(child.number)
    .fetch_all(&mut *conn)
    .await?;
    let open = child.state == "OPEN";
    if items.is_empty() && open {
        let input = ItemInput {
            id: format!("issue-{}", child.number),
            title: child.title.clone(),
            body: child.body.clone(),
            acceptance: child.acceptance.clone().unwrap_or_default(),
            repo: Some(repo),
            issue_number: Some(child.number),
            closes_issue: true,
            priority: child.priority(),
            input: [
                ("landing_metrics", child.landing_metrics()),
                ("target_files", issue_format::target_files(&child.body)),
            ]
            .into_iter()
            .filter_map(|(name, value)| Some((name.to_owned(), value?)))
            .collect(),
            ..ItemInput::default()
        };
        return match items::add(conn, project, input, ACTOR, true).await {
            Ok(_) => Ok(true),
            Err(error)
                if error
                    .context
                    .get("reason")
                    .is_some_and(|reason| reason == ELSEWHERE) =>
            {
                Ok(false)
            }
            Err(error) => Err(error.into()),
        };
    }
    let elsewhere = |(by, _): &(Json<Item>, bool)| {
        by.closes_issue && by.project_id != project.id && by.pending_parent.is_none()
    };
    let ours = !items.iter().any(elsewhere);
    for (Json(item), own) in items {
        if item.project_id != project.id {
            continue;
        }
        let at = (&*item.project_id, &*item.id);
        let stopped = item.status_reason.as_ref().map(|by| &by["cancelled"]);
        let closed = item.closed()
            || item.status == ItemStatus::Cancelled && stopped == Some(&json!(CLOSED));
        let ending = || {
            let reason = CLOSED.to_owned();
            match child.completed() {
                true => Action::Finish { reason },
                false => Action::Cancel { reason },
            }
        };
        let action = match item.status {
            _ if closed && open => {
                if own {
                    adopt(conn, workspaces, &item, child).await?;
                }
                let reason = REOPENED.to_owned();
                Action::Reopen { reason }
            }
            _ if closed && item.closed() != child.completed() => ending(),
            ItemStatus::Done if open && item.closes_issue => {
                restart(conn, workspaces, project, &item, child, own).await?;
                continue;
            }
            ItemStatus::NeedsDecision if open && own && item.closes_issue => {
                adopt(conn, workspaces, &item, child).await?;
                if !unlisted(&item, child, own)
                    && (control::answer(conn, workspaces, item.uid, (UNLISTED, "go"), ACTOR)
                        .await?
                        || control::answer(conn, workspaces, item.uid, (OLD_UNLISTED, "go"), ACTOR)
                            .await?)
                {
                    control::repin(&mut *conn, workspaces, at, None, ACTOR, REOPENED).await?;
                }
                continue;
            }
            ItemStatus::Done | ItemStatus::Cancelled => continue,
            _ if !open && by_person(conn, &item, child).await? => ending(),
            _ if own => {
                adopt(conn, workspaces, &item, child).await?;
                continue;
            }
            _ => continue,
        };
        control::act(&mut *conn, workspaces, at, &action, ACTOR).await?;
    }
    Ok(ours)
}

fn changes(item: &Item, child: &Child, follows: bool) -> Map<String, Value> {
    let mut changes = Map::new();
    let mut input = item.spec.input.clone();
    if input["landing_metrics"].is_null()
        && let Some(metrics) = child.landing_metrics()
    {
        input["landing_metrics"] = metrics;
    }
    if follows && let Some(fields) = input.as_object_mut() {
        match issue_format::target_files(&child.body) {
            Some(files) => fields.insert("target_files".to_owned(), files),
            None => fields.remove("target_files"),
        };
    }
    if input != item.spec.input {
        changes.insert("input".to_owned(), input);
    }
    if item.title != child.title {
        changes.insert("title".to_owned(), json!(child.title));
    }
    if item.spec.body != child.body {
        changes.insert("body".to_owned(), json!(child.body));
    }
    if let Some(listed) = child
        .acceptance
        .as_ref()
        .filter(|by| **by != item.spec.acceptance)
    {
        changes.insert("acceptance".to_owned(), json!(listed));
    }
    if let Some(priority) = child.priority().filter(|_| item.priority.is_none()) {
        changes.insert("priority".to_owned(), json!(priority));
    }
    changes
}

async fn adopt(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    item: &Item,
    child: &Child,
) -> Result<()> {
    let files = item.spec.input.get("target_files");
    let follows = item.pipeline_revision_id.is_none()
        && files != issue_format::target_files(&child.body).as_ref()
        && (files.is_none()
            || sqlx::query_scalar(LISTED)
                .bind(item.uid)
                .bind(ACTOR)
                .fetch_one(&mut *conn)
                .await?);
    let changes = changes(item, child, follows);
    if !changes.is_empty() {
        let at = (&*item.project_id, &*item.id);
        control::patch(&mut *conn, workspaces, at, item.revision, changes, ACTOR).await?;
    }
    Ok(())
}

async fn by_person(conn: &mut PgConnection, item: &Item, child: &Child) -> Result<bool> {
    let closed = child
        .changed("ClosedEvent")
        .filter(|by| by.closer.is_none() || item.pipeline_revision_id.is_none());
    let Some(closed) = closed else {
        return Ok(false);
    };
    let quiet = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM stage_runs WHERE item_uid = $1 AND reserved_at <= $2
             AND state <> 'settled' AND executor->>'type' = 'tool')",
    );
    let quiet = quiet.bind(item.uid).bind(closed.created_at);
    Ok(quiet.fetch_one(&mut *conn).await?)
}

async fn returned(conn: &mut PgConnection, item: &Item, child: &Child) -> Result<Option<Action>> {
    let Some(reopened) = child.changed("ReopenedEvent") else {
        return Ok(None);
    };
    let (definition, again, split): (Value, bool, bool) = sqlx::query_as(
        "SELECT definition,
             COALESCE($2 > (SELECT MAX(reserved_at) FROM stage_runs WHERE item_uid = $3), false),
             EXISTS (SELECT 1 FROM stage_runs WHERE item_uid = $3 AND evidence ? 'split'
                 AND (outcome = 'passed' OR accepted_by IS NOT NULL AND revoked_at IS NULL))
         FROM project_pipeline_revisions WHERE id = $1",
    )
    .bind(item.pipeline_revision_id)
    .bind(reopened.created_at)
    .bind(item.uid)
    .fetch_one(&mut *conn)
    .await?;
    let definition = pipelines::parse(&definition)?;
    let judge = definition
        .stages
        .iter()
        .rev()
        .find(|stage| stage.judges().is_some());
    let splitter = definition.splitter().filter(|_| split);
    let back = splitter.map(|stage| &*stage.id);
    let back = back.or_else(|| judge.and_then(Stage::sends_back));
    let Some(stage) = back.filter(|_| again) else {
        return Ok(None);
    };
    let said = child.trusted_since(reopened.created_at - WITH_REOPENING);
    Ok(Some(Action::Redo {
        stage: stage.to_owned(),
        key: String::new(),
        reason: match said.filter(|by| !by.body.trim().is_empty()) {
            Some(by) => format!("{REOPENED} {}", by.body),
            None => REOPENED.to_owned(),
        },
    }))
}

fn unlisted(item: &Item, child: &Child, own: bool) -> bool {
    let listed = child.acceptance.as_ref().filter(|_| own);
    listed.unwrap_or(&item.spec.acceptance).is_empty()
}

async fn restart(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    project: &Project,
    item: &Item,
    child: &Child,
    own: bool,
) -> Result<()> {
    let Some(redo) = returned(conn, item, child).await? else {
        return Ok(());
    };
    if own {
        adopt(conn, workspaces, item, child).await?;
    }
    let at = (&*item.project_id, &*item.id);
    if !unlisted(item, child, own) {
        control::repin(&mut *conn, workspaces, at, Some(&redo), ACTOR, REOPENED).await?;
    } else if project.live() {
        control::act(&mut *conn, workspaces, at, &redo, ACTOR).await?;
        runs::ask_person(conn, workspaces, item.uid, UNLISTED.to_owned(), ACTOR).await?;
    }
    Ok(split::unlink(conn, item, ACTOR).await?)
}

type Moved = (Uuid, String, Value, Option<String>, Option<i64>);

pub(super) async fn move_parents(
    pool: &PgPool,
    adapter: &dyn GitHubAdapter,
    project: &str,
    muted: &[String],
) -> Result<()> {
    let moved: Vec<Moved> = sqlx::query_as(
        "SELECT i.uid, i.repo, i.pending_parent, p.repo, p.umbrella_issue
         FROM project_items i JOIN projects p ON p.id = i.project_id
         WHERE i.pending_parent IS NOT NULL AND i.repo IS NOT NULL AND i.repo <> ALL($2)
           AND p.id = $1",
    )
    .bind(project)
    .bind(muted)
    .fetch_all(pool)
    .await?;
    for (uid, repo, pending, home, umbrella) in moved {
        let number = pending["issue"].as_i64().unwrap_or_default();
        let moving = async {
            let child = issue(adapter, PARENT, &repo, number, None).await?;
            let now = &child["parent"];
            let (change, parent) = match home.zip(umbrella) {
                Some((home, umbrella)) => (
                    ADOPT,
                    issue(adapter, PARENT, &home, umbrella, None).await?["id"].take(),
                ),
                None => (RELEASE, now["id"].clone()),
            };
            let left = change == RELEASE && now["number"] != pending["from"];
            let ids = parent.as_str().zip(child["id"].as_str());
            if let Some((parent, child)) = ids.filter(|_| !left) {
                let fields = [("parent", parent.to_owned()), ("child", child.to_owned())];
                graphql(adapter, change, &fields).await?;
            }
            let done = "UPDATE project_items SET pending_parent = NULL
                        WHERE uid = $1 AND pending_parent = $2";
            let done = sqlx::query(done).bind(uid).bind(&pending);
            done.execute(pool).await?;
            anyhow::Ok(())
        };
        if let Err(error) = moving.await {
            tracing::warn!(repo, issue = number, %error, "sub-issue not moved");
        }
    }
    Ok(())
}

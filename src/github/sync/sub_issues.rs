use std::time::Duration;

use anyhow::{Error, Result, bail};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;

use crate::db::projects::control::{self, Action};
use crate::db::projects::items::{self, Item, ItemInput, Priority};
use crate::db::projects::{self, Project, ProjectStatus, Workspaces, pipelines};
use crate::domain::pipeline::{Criterion, ItemStatus, Stage};
use crate::github::GitHubAdapter;

const ACTOR: &str = "github-sync";
const CLOSED: &str = "GitHub 이슈가 닫혔습니다.";
const REOPENED: &str = "GitHub 이슈가 다시 열렸습니다.";
const CALL_LIMIT: Duration = Duration::from_secs(30);
const WITH_REOPENING: TimeDelta = TimeDelta::seconds(60);
const CHILDREN: &str = "query($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) { issue(number: $number) { subIssues(first: 100) { nodes {
    number title body state repository { nameWithOwner } labels(first: 50) { nodes { name } }
    timelineItems(itemTypes: [CLOSED_EVENT, REOPENED_EVENT], last: 1) { nodes { __typename
      ... on ClosedEvent { createdAt closer { __typename } } ... on ReopenedEvent { createdAt } } }
  } } } } }";
const COMMENTS: &str =
    "query($owner: String!, $name: String!, $number: Int!, $before: String) {
  repository(owner: $owner, name: $name) { issue(number: $number) { state
    timelineItems(itemTypes: [REOPENED_EVENT], last: 1) { nodes { ... on ReopenedEvent { createdAt } } }
    comments(last: 20, before: $before) {
    nodes { createdAt body authorAssociation author { __typename login } }
    pageInfo { hasPreviousPage startCursor }
  } } } }";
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
struct Child {
    number: i64,
    title: String,
    body: String,
    state: String,
    repository: Value,
    labels: Nodes<Value>,
    timeline_items: Nodes<Event>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    #[serde(rename = "__typename", default)]
    kind: String,
    created_at: DateTime<Utc>,
    closer: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    created_at: DateTime<Utc>,
    body: String,
    author_association: Option<String>,
    author: Option<Value>,
}

impl Comment {
    fn trusted(&self) -> bool {
        let Some(author) = &self.author else {
            return false;
        };
        let Some(login) = author["login"].as_str().filter(|login| !login.is_empty()) else {
            return false;
        };
        let Some(kind) = author["__typename"].as_str() else {
            return false;
        };
        (matches!(
            kind,
            "User" | "Bot" | "Organization" | "EnterpriseUserAccount" | "Mannequin"
        ) && matches!(
            self.author_association.as_deref(),
            Some("OWNER" | "MEMBER" | "COLLABORATOR")
        )) || kind == "Bot" && login == "github-actions"
    }
}

impl Child {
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

    fn acceptance(&self) -> Vec<Criterion> {
        let lines = self.body.lines().map(str::trim);
        let listed = lines.skip_while(|line| !line.starts_with("## DoD")).skip(1);
        let listed = listed.take_while(|line| !line.starts_with("## "));
        let texts = listed.filter_map(|line| line.strip_prefix("- [")?.split_once("] "));
        let rules = texts.enumerate().map(|(index, (_, text))| Criterion {
            id: format!("dod-{}", index + 1),
            text: text.to_owned(),
        });
        rules.collect()
    }

    fn changed(&self, kind: &str) -> Option<&Event> {
        self.timeline_items.nodes.iter().find(|by| by.kind == kind)
    }
}

async fn graphql(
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
    before: Option<&str>,
) -> Result<Value> {
    let (owner, name) = repo.split_once('/').unwrap_or_default();
    let mut fields = vec![
        ("owner", owner.to_owned()),
        ("name", name.to_owned()),
        ("number", number.to_string()),
    ];
    fields.extend(before.map(|cursor| ("before", cursor.to_owned())));
    let mut data = graphql(adapter, query, &fields).await?;
    Ok(data["repository"]["issue"].take())
}

pub(super) async fn sync_sub_issues(
    pool: &PgPool,
    repo: &str,
    adapter: &dyn GitHubAdapter,
    workspaces: &Workspaces,
) -> Result<()> {
    move_parents(pool, repo, adapter).await?;
    for project in projects::list(pool).await? {
        let here = project
            .repo
            .as_ref()
            .is_some_and(|by| by.eq_ignore_ascii_case(repo));
        let umbrella = project.umbrella_issue.filter(|_| here);
        let Some(umbrella) = umbrella.filter(|_| project.status != ProjectStatus::Archived) else {
            continue;
        };
        let reading = async {
            let mut listed = issue(adapter, CHILDREN, repo, umbrella, None).await?;
            let children: Nodes<Child> = serde_json::from_value(listed["subIssues"].take())?;
            anyhow::Ok(children.nodes)
        };
        let children = reading.await.unwrap_or_else(|error| {
            tracing::warn!(project = %project.id, umbrella, %error, "umbrella issue not read");
            Vec::new()
        });
        for child in children {
            if let Err(error) = follow(pool, workspaces, &project, &child, adapter).await {
                let (project, issue) = (&project.id, child.number);
                tracing::warn!(project, issue, %error, "sub-issue not followed");
            }
        }
    }
    Ok(())
}

async fn follow(
    pool: &PgPool,
    workspaces: &Workspaces,
    project: &Project,
    child: &Child,
    adapter: &dyn GitHubAdapter,
) -> Result<()> {
    let repo = child.repository["nameWithOwner"].as_str();
    let items: Vec<Json<Item>> = sqlx::query_scalar(
        "SELECT to_jsonb(i) FROM project_items i
         WHERE LOWER(repo) = LOWER($1) AND issue_number = $2 AND eval IS NULL ORDER BY uid",
    )
    .bind(repo)
    .bind(child.number)
    .fetch_all(pool)
    .await?;
    let (open, own) = (child.state == "OPEN", format!("issue-{}", child.number));
    if items.is_empty() && open {
        let input = ItemInput {
            id: own,
            title: child.title.clone(),
            body: child.body.clone(),
            acceptance: child.acceptance(),
            repo: repo.map(str::to_owned),
            issue_number: Some(child.number),
            closes_issue: true,
            priority: child.priority(),
            ..ItemInput::default()
        };
        items::create(pool, &project.id, input, ACTOR).await?;
        return Ok(());
    }
    for Json(item) in items {
        let at = (&*item.project_id, &*item.id);
        let stopped = item.status_reason.as_ref().map(|by| &by["cancelled"]);
        let action = match item.status {
            ItemStatus::Done if open && item.closes_issue => {
                restart(pool, workspaces, &item, child, item.id == own, adapter).await?;
                continue;
            }
            ItemStatus::Cancelled if open && stopped == Some(&json!(CLOSED)) => {
                let reason = REOPENED.to_owned();
                Action::Reopen { reason }
            }
            ItemStatus::Done | ItemStatus::Cancelled => continue,
            _ if !open && by_person(pool, &item, child).await? => {
                let reason = CLOSED.to_owned();
                Action::Cancel { reason }
            }
            _ if item.id == own => {
                adopt(pool, workspaces, &item, child).await?;
                continue;
            }
            _ => continue,
        };
        control::act(pool, workspaces, at, &action, ACTOR).await?;
    }
    Ok(())
}

fn changes(item: &Item, child: &Child) -> Map<String, Value> {
    let mut changes = Map::new();
    if item.title != child.title {
        changes.insert("title".to_owned(), json!(child.title));
    }
    if item.spec.body != child.body {
        changes.insert("body".to_owned(), json!(child.body));
        let listed = child.acceptance();
        if !listed.is_empty() {
            changes.insert("acceptance".to_owned(), json!(listed));
        }
    }
    if let Some(priority) = child.priority().filter(|_| item.priority.is_none()) {
        changes.insert("priority".to_owned(), json!(priority));
    }
    changes
}

async fn adopt(pool: &PgPool, workspaces: &Workspaces, item: &Item, child: &Child) -> Result<()> {
    let changes = changes(item, child);
    if !changes.is_empty() {
        let at = (&*item.project_id, &*item.id);
        control::patch(pool, workspaces, at, item.revision, changes, ACTOR).await?;
    }
    Ok(())
}

async fn by_person(pool: &PgPool, item: &Item, child: &Child) -> Result<bool> {
    let closed = child
        .changed("ClosedEvent")
        .filter(|by| by.closer.is_none());
    let Some(closed) = closed else {
        return Ok(false);
    };
    let quiet = sqlx::query_scalar(
        "SELECT NOT EXISTS (SELECT 1 FROM stage_runs WHERE item_uid = $1 AND reserved_at <= $2
             AND state <> 'settled' AND executor->>'type' = 'tool')",
    );
    let quiet = quiet.bind(item.uid).bind(closed.created_at);
    Ok(quiet.fetch_one(pool).await?)
}

async fn restart(
    pool: &PgPool,
    workspaces: &Workspaces,
    item: &Item,
    child: &Child,
    own: bool,
    adapter: &dyn GitHubAdapter,
) -> Result<()> {
    let Some(reopened) = child.changed("ReopenedEvent") else {
        return Ok(());
    };
    let (definition, again): (Value, bool) = sqlx::query_as(
        "SELECT definition, $2 > (SELECT MAX(settled_at) FROM stage_runs WHERE item_uid = $3)
         FROM project_pipeline_revisions WHERE id = $1",
    )
    .bind(item.pipeline_revision_id)
    .bind(reopened.created_at)
    .bind(item.uid)
    .fetch_one(pool)
    .await?;
    let definition = pipelines::parse(&definition)?;
    let judge = definition
        .stages
        .iter()
        .rev()
        .find(|stage| stage.judges().is_some());
    let Some(stage) = judge.and_then(Stage::sends_back).filter(|_| again) else {
        return Ok(());
    };
    let Some(repo) = child.repository["nameWithOwner"].as_str() else {
        bail!("sub-issue repository missing");
    };
    let reason = reopen_reason(adapter, repo, child.number, reopened.created_at).await?;
    let redo = Action::Redo {
        stage: stage.to_owned(),
        key: String::new(),
        reason,
    };
    let at = (&*item.project_id, &*item.id);
    if own {
        adopt(pool, workspaces, item, child).await?;
    }
    control::repin(pool, workspaces, at, Some(&redo), ACTOR, REOPENED).await?;
    Ok(())
}

async fn reopen_reason(
    adapter: &dyn GitHubAdapter,
    repo: &str,
    number: i64,
    reopened: DateTime<Utc>,
) -> Result<String> {
    let mut before = None;
    let since = reopened - WITH_REOPENING;
    loop {
        let mut issue = issue(adapter, COMMENTS, repo, number, before.as_deref()).await?;
        let events: Nodes<Event> = serde_json::from_value(issue["timelineItems"].take())?;
        if issue["state"] != "OPEN"
            || !events
                .nodes
                .iter()
                .any(|event| event.created_at == reopened)
        {
            bail!("sub-issue reopening changed while reading comments");
        }
        let page = &mut issue["comments"];
        let comments: Vec<Comment> = serde_json::from_value(page["nodes"].take())?;
        for by in comments.into_iter().rev() {
            if by.created_at < since {
                return Ok(REOPENED.to_owned());
            }
            if by.trusted() {
                return Ok(if by.body.is_empty() {
                    REOPENED.to_owned()
                } else {
                    format!("{REOPENED} {}", by.body)
                });
            }
        }
        let info = &page["pageInfo"];
        match (
            info["hasPreviousPage"].as_bool(),
            info["startCursor"].as_str(),
        ) {
            (Some(false), _) => return Ok(REOPENED.to_owned()),
            (Some(true), Some(cursor))
                if Some(cursor) != before.as_deref() && !cursor.is_empty() =>
            {
                before = Some(cursor.to_owned());
            }
            _ => bail!("invalid sub-issue comment cursor"),
        }
    }
}

async fn move_parents(pool: &PgPool, repo: &str, adapter: &dyn GitHubAdapter) -> Result<()> {
    let moved: Vec<(Uuid, Value, Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT i.uid, i.pending_parent, p.repo, p.umbrella_issue
         FROM project_items i JOIN projects p ON p.id = i.project_id
         WHERE i.pending_parent IS NOT NULL AND LOWER(i.repo) = LOWER($1)",
    )
    .bind(repo)
    .fetch_all(pool)
    .await?;
    for (uid, pending, home, umbrella) in moved {
        let number = pending["issue"].as_i64().unwrap_or_default();
        let moving = async {
            let child = issue(adapter, PARENT, repo, number, None).await?;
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

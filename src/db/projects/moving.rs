use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;

use super::error::Result;
use super::events::record;
use super::items::{self, Item};
use super::runs::open;
use super::{Control, Workspaces, conflict, fresh, invalid, lock, write};
use crate::utils::dag;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Move {
    pub to_project: String,
    #[serde(default)]
    pub with: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub expected_revision: Option<i64>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(rename = "ProjectItemMove"))]
pub struct Moved {
    pub project_id: String,
    pub items: Vec<String>,
    pub detached: Vec<(String, String)>,
    pub dry_run: bool,
}

fn split(
    edges: &HashMap<String, Vec<String>>,
    released: &BTreeSet<&str>,
    ended: &BTreeSet<&str>,
    moved: &BTreeSet<&str>,
) -> Result<Vec<(String, String)>> {
    let mut pulls: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut detached = Vec::new();
    for (item, needs) in edges {
        for need in needs {
            if !released.contains(&**need) {
                pulls.entry(item).or_default().push(need);
            }
            if !ended.contains(&**item) {
                pulls.entry(need).or_default().push(item);
            }
            if moved.contains(&**item) != moved.contains(&**need) {
                detached.push((item.clone(), need.clone()));
            }
        }
    }
    let pulled = moved.iter().flat_map(|item| dag::reachable(item, &pulls));
    let left: BTreeSet<_> = pulled.filter(|item| !moved.contains(item)).collect();
    if left.is_empty() {
        detached.sort();
        return Ok(detached);
    }
    let refused = invalid("dependency_split", "이어진 일감을 함께 옮겨야 합니다.");
    Err(refused.with_context("suggested_with", left))
}

pub async fn transfer(
    pool: &PgPool,
    workspaces: &Workspaces,
    (from, id): (&str, &str),
    wanted: &Move,
    actor: &str,
) -> Result<Moved> {
    let to = &*wanted.to_project;
    if from == to || !wanted.dry_run && wanted.reason.trim().is_empty() {
        let rule = "다른 프로젝트와 옮기는 이유를 적으세요.";
        return Err(invalid("move_invalid", rule));
    }
    let mut tx = pool.begin().await?;
    let first = lock(&mut tx, from.min(to)).await?;
    let second = lock(&mut tx, from.max(to)).await?;
    let mut sides = if from < to {
        [first, second]
    } else {
        [second, first]
    };
    let listed: Vec<(uuid::Uuid, String, bool, bool)> = sqlx::query_as(
        "SELECT uid, id, released_at IS NOT NULL, status IN ('done', 'cancelled')
         FROM project_items WHERE project_id = $1",
    )
    .bind(from)
    .fetch_all(&mut *tx)
    .await?;
    let mut moved: BTreeSet<&str> = wanted.with.iter().map(String::as_str).collect();
    moved.insert(id);
    let mut uids = Vec::new();
    for item in &moved {
        uids.push(items::uid(&mut tx, from, item).await?);
    }
    let rows = items::locked(&mut tx, from, &uids).await?;
    let lead = rows
        .iter()
        .find(|item| item.id == id)
        .map_or(0, |item| item.revision);
    match wanted.expected_revision {
        Some(expected) => fresh("item", expected, lead)?,
        None if wanted.dry_run => {}
        None => return Err(invalid("revision_missing", "expected_revision을 적으세요.")),
    }
    let released = listed
        .iter()
        .filter(|row| row.2)
        .map(|row| &*row.1)
        .collect();
    let ended = listed
        .iter()
        .filter(|row| row.3)
        .map(|row| &*row.1)
        .collect();
    let edges = items::edges(&mut tx, from).await?;
    let detached = split(&edges, &released, &ended, &moved)?;
    for side in &sides {
        if wanted.depends_on.is_empty()
            && detached.is_empty()
            && !edges
                .iter()
                .any(|(item, needs)| moved.contains(item.as_str()) && !needs.is_empty())
        {
            side.editable()?;
        } else {
            side.graph_editable(&mut tx, true).await?;
        }
    }
    sqlx::query(
        "DELETE FROM project_item_deps
         WHERE (item_uid = ANY($1)) <> (depends_on_uid = ANY($1)) AND project_id = $2",
    )
    .bind(&uids)
    .bind(from)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE project_item_deps SET project_id = $2 WHERE item_uid = ANY($1)")
        .bind(&uids)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    let parents = sides.each_ref().map(|side| side.umbrella_issue);
    let mut lead = None;
    for item in rows {
        let parent = item.issue_number.filter(|_| item.closes_issue).map(|issue| {
            json!({"repo": item.repo, "issue": issue, "from": parents[0], "to": parents[1]})
        });
        let next = Item {
            project_id: to.to_owned(),
            revision: item.revision + 1,
            pending_parent: parent.or(item.pending_parent),
            ..item
        };
        items::write(&mut tx, &next).await?;
        let mut open = open(&mut tx, next.uid, true, workspaces).await?;
        open.case.release(|_| false);
        for run in open.case.runs.iter_mut().filter(|run| run.open()) {
            if sides[1].control != Control::Running {
                let rule = "멈춘 프로젝트로는 도는 일감을 옮기지 않습니다.";
                return Err(conflict("target_stopped", rule).with_context("item", next.id));
            }
            run.control_epoch = open.case.control_epoch;
            if let Some(ask) = &mut run.input.ask {
                ask.caps.remove("project");
            }
        }
        open.save(&mut tx, actor).await?;
        lead = lead.or((next.id == id).then_some(next));
    }
    if let Some(lead) = lead.filter(|_| !wanted.depends_on.is_empty()) {
        let mut needs = edges[id].clone();
        needs.retain(|need| moved.contains(&**need));
        needs.extend(wanted.depends_on.iter().cloned());
        items::depend(&mut tx, &lead, true, &needs).await?;
    }
    items::refresh(&mut tx, &uids, actor).await?;
    let moved: Vec<_> = moved.into_iter().map(str::to_owned).collect();
    for (side, kind) in sides.iter_mut().zip(["items_moved_out", "items_moved_in"]) {
        side.revision += 1;
        write(&mut tx, side).await?;
        let change = json!({
            "from": from, "to": to, "items": moved, "detached": detached, "reason": wanted.reason,
        });
        record(&mut tx, side.at(), kind, actor, change).await?;
    }
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut *tx)
        .await?;
    match wanted.dry_run {
        true => tx.rollback().await?,
        false => tx.commit().await?,
    }
    Ok(Moved {
        project_id: to.to_owned(),
        items: moved,
        detached,
        dry_run: wanted.dry_run,
    })
}

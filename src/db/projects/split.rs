use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{Connection, PgConnection};
use uuid::Uuid;

use super::error::{Cause, ProjectError, Result};
use super::events::record;
use super::items::Item;
use super::runs::{NO_SEAT, Open, open};
use super::{Workspaces, invalid, items, named};
use crate::domain::pipeline::{
    Action, Criterion, ITEMS, ItemInput, ItemStatus, Kind, OutputKind, Run, Spec,
};

const MOST: usize = 10;
const SERVER_FILLS: [&str; 6] = [
    "repo",
    "issue_number",
    "priority",
    "closes_issue",
    "skip",
    "roi",
];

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

pub(super) fn lists(report: &Value) -> bool {
    !report["outputs"][ITEMS].is_null()
}

pub(super) async fn check<Missing>(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    open: &Open,
    (run, report): (&Run, &Value),
    actor: &str,
    missing_files: impl FnOnce(String, Vec<String>) -> Missing,
) -> Result<()>
where
    Missing: Future<Output = Option<Vec<String>>>,
{
    let splitter = open.case.definition.splitter();
    let ours = splitter.is_some_and(|stage| stage.id == run.stage_id) && run.kind == Kind::Work;
    if !ours || !run.open() || report["status"] != "ok" || !lists(report) {
        return Ok(());
    }
    let written = &report["outputs"][ITEMS];
    let live = live(open).map(|child| {
        let needs = child.depends_on.iter().map(|id| place(&open.item.id, id));
        json!({"id": place(&open.item.id, &child.id), "depends_on": Vec::from_iter(needs),
               "input": {"new_files": child.new_files}})
    });
    let live = Vec::from_iter(live);
    let wanted = wanted_files(written, &live);
    let repo = open.item.repo.as_ref().or(open.project.repo.as_ref());
    let missing = match repo.filter(|_| !wanted.is_empty()) {
        Some(repo) => {
            let paths: BTreeSet<_> = wanted.iter().map(|by| by.1.to_owned()).collect();
            missing_files(repo.clone(), Vec::from_iter(paths)).await
        }
        None => None,
    };
    let missing = missing.unwrap_or_default();
    let gone = wanted
        .iter()
        .filter(|(_, path)| missing.iter().any(|by| by == path));
    let gone = gone.map(|(id, path)| {
        format!("{id} 일감의 {path}가 main에 없어요. 새로 만들 파일이면 new_files에도 적으세요.")
    });
    let mut trial = conn.begin().await?;
    build(
        &mut trial,
        workspaces,
        open,
        (written, ""),
        gone.collect(),
        actor,
    )
    .await?;
    trial.rollback().await?;
    Ok(())
}

pub(super) async fn make(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    open: &mut Open,
    actor: &str,
) -> Result<()> {
    if !open.startable() || open.item.eval.is_some() {
        return Ok(());
    }
    let Some((run, draft)) = open.case.to_split() else {
        return Ok(());
    };
    let Some(written) = draft.outputs.get(ITEMS).and_then(|made| made.value.clone()) else {
        return Ok(());
    };
    let (id, stage) = (run.id, run.stage_id.clone());
    let designs = draft
        .outputs
        .values()
        .filter(|made| made.kind == OutputKind::File);
    let designs: Vec<_> = designs
        .map(|made| format!("/api/project-artifacts/{}", made.hash))
        .collect();
    let mut trial = conn.begin().await?;
    let built = build(
        &mut trial,
        workspaces,
        open,
        (&written, &designs.join(", ")),
        Vec::new(),
        actor,
    )
    .await;
    let family = match built {
        Ok(None) => return Ok(trial.rollback().await?),
        Ok(Some(family)) => family,
        Err(error) if matches!(error.cause, Cause::Database | Cause::ReadUnavailable) => {
            return Err(error);
        }
        Err(error) => {
            trial.rollback().await?;
            let reason = format!("일감을 나누지 못했어요.\n{}", error.message);
            open.case.redo(&stage, "", &reason)?;
            let key = String::new();
            let action = Action::Redo { stage, key, reason };
            open.notes.push(("item_action", json!(action)));
            return Ok(());
        }
    };
    let change = json!({"changes": {"depends_on": family.needs}, "split": id});
    record(&mut trial, open.item.at(), "item_changed", actor, change).await?;
    trial.commit().await?;
    open.case.split_into(id, &family.children);
    open.needs = family.needs;
    open.item.revision += 1;
    open.children = children(conn, &open.item.project_id, &open.case.children()).await?;
    open.blocked = open.needs.iter().any(|id| {
        let child = open.child(id);
        child.is_some_and(|child| child.status != ItemStatus::Done)
    });
    Ok(())
}

pub async fn unlink(conn: &mut PgConnection, item: &Item, actor: &str) -> Result<()> {
    let cut = sqlx::query(
        "DELETE FROM project_item_deps e USING project_items c
         WHERE e.item_uid = $1 AND c.uid = e.depends_on_uid AND c.status = 'done'
           AND c.id IN (SELECT jsonb_array_elements_text(r.evidence->'split') FROM stage_runs r
               WHERE r.item_uid = $1 AND jsonb_typeof(r.evidence->'split') = 'array')",
    );
    let cut = cut.bind(item.uid).execute(&mut *conn).await?;
    if cut.rows_affected() == 0 {
        return Ok(());
    }
    let needs: Vec<String> = sqlx::query_scalar(
        "SELECT d.id FROM project_item_deps e JOIN project_items d ON d.uid = e.depends_on_uid
         WHERE e.item_uid = $1 ORDER BY d.id",
    )
    .bind(item.uid)
    .fetch_all(&mut *conn)
    .await?;
    let change = json!({"changes": {"depends_on": needs}});
    record(conn, item.at(), "item_changed", actor, change).await
}

async fn cancel(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    (project, id): (&str, &str),
    action: &Action,
    actor: &str,
) -> Result<Vec<Uuid>> {
    let uid = items::uid(conn, project, id).await?;
    let mut child = open(conn, uid, true, workspaces).await?;
    child.notes.push(("item_action", json!(action)));
    let cancel = action.apply(&mut child)?;
    child.save(conn, actor).await?;
    Ok(cancel)
}

pub(super) async fn cancel_rest(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    open: &Open,
    action: &Action,
    actor: &str,
) -> Result<Vec<Uuid>> {
    let over = [ItemStatus::Done, ItemStatus::Cancelled];
    let mut cancelled = Vec::new();
    for child in open.linked().filter(|child| !over.contains(&child.status)) {
        let at = (&*open.item.project_id, &*child.id);
        cancelled.extend(cancel(conn, workspaces, at, action, actor).await?);
    }
    Ok(cancelled)
}

pub(super) async fn again(
    conn: &mut PgConnection,
    open: &mut Open,
    asked: &Run,
    actor: &str,
) -> Result<()> {
    let Some(stage) = open.case.split().map(|run| run.stage_id.clone()) else {
        return Ok(());
    };
    let workspaces = open.workspace().cloned();
    let workspaces = workspaces.map(|by| (open.project.workspace_id.clone(), by));
    let workspaces = Workspaces::from_iter(workspaces);
    let parent = open.item.id.clone();
    let action = Action::Cancel {
        reason: format!("{parent} 일감을 다시 나눕니다."),
    };
    let failed = |child: &&Child| child.status == ItemStatus::Failed;
    for child in open.linked().filter(failed) {
        let at = (&*open.item.project_id, &*child.id);
        cancel(conn, &workspaces, at, &action, actor).await?;
    }
    open.children = children(conn, &open.item.project_id, &open.case.children()).await?;
    open.blocked = false;
    let (gone, live): (Vec<_>, Vec<_>) = open
        .linked()
        .partition(|child| child.status == ItemStatus::Cancelled);
    let held = |rule: &&Criterion| {
        let mut rules = live.iter().flat_map(|child| &child.acceptance);
        rules.any(|by| by.id == rule.id && plain(&by.text) == plain(&rule.text))
    };
    let rules = open.case.spec.acceptance.iter();
    let left: Vec<_> = rules
        .filter(|rule| !held(rule))
        .map(|rule| &*rule.id)
        .collect();
    let listed = |children: &[&Child]| {
        let ids = children.iter().map(|child| place(&parent, &child.id));
        ids.collect::<Vec<_>>().join(", ")
    };
    let mut reason = vec!["남은 완료 기준을 새 일감으로 다시 나누세요.".to_owned()];
    let comment = asked.verdict.as_ref().and_then(|by| by.comment.clone());
    reason.extend(comment);
    if !left.is_empty() {
        reason.push(format!("남은 완료 기준: {}", left.join(", ")));
    }
    if !live.is_empty() {
        let live = listed(&live);
        reason.push(format!("그대로 두는 일감(목록에 넣지 않음): {live}"));
    }
    if !gone.is_empty() {
        let gone = listed(&gone);
        reason.push(format!("취소한 일감(같은 id로 넣으면 다시 열림): {gone}"));
    }
    open.case.redo(&stage, "", &reason.join("\n"))?;
    Ok(())
}

fn live(open: &Open) -> impl Iterator<Item = &Child> {
    let live = |child: &&Child| child.status != ItemStatus::Cancelled;
    open.linked().filter(live)
}

fn wanted_files<'a>(written: &'a Value, live: &'a [Value]) -> Vec<(&'a str, &'a str)> {
    fn texts(value: &Value) -> Vec<&str> {
        let listed = value.as_array().into_iter().flatten();
        listed.filter_map(Value::as_str).collect()
    }
    let listed = written.as_array().map_or(&[][..], Vec::as_slice);
    let mut wanted = Vec::new();
    for item in listed {
        let mut made = Vec::new();
        let mut seen = BTreeSet::new();
        let mut left = vec![item];
        while let Some(by) = left.pop() {
            if seen.insert(by["id"].as_str()) {
                made.extend(texts(&by["input"]["new_files"]));
                let needs = texts(&by["depends_on"]);
                let ahead = |by: &&Value| by["id"].as_str().is_some_and(|id| needs.contains(&id));
                left.extend(listed.iter().chain(live).filter(ahead));
            }
        }
        let id = item["id"].as_str().unwrap_or_default();
        let files = texts(&item["input"]["target_files"]).into_iter();
        let files = files.filter(|path| items::file_path(path) && !made.contains(path));
        wanted.extend(files.map(|path| (id, path)));
    }
    wanted
}

struct Family {
    children: Vec<String>,
    needs: Vec<String>,
}

fn plain(text: &str) -> String {
    text.split_whitespace().collect()
}

fn place<'a>(parent: &str, id: &'a str) -> &'a str {
    let short = id.strip_prefix(parent).and_then(|id| id.strip_prefix('-'));
    short.unwrap_or(id)
}

fn said(error: &ProjectError) -> String {
    let path = error.context.get("path").and_then(Value::as_array);
    let path = path.map(|path| {
        path.iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" → ")
    });
    let named = ["dependency", "id"].map(|key| error.context.get(key)?.as_str().map(str::to_owned));
    let more = path.or_else(|| named.into_iter().flatten().next());
    match more {
        Some(more) => format!("{} ({more})", error.message),
        None => error.message.clone(),
    }
}

fn read(parent: &str, written: &Value, problems: &mut Vec<String>) -> Result<Vec<ItemInput>> {
    let rule = "items에는 일감 목록을 배열로 내세요.";
    let listed = written
        .as_array()
        .ok_or_else(|| invalid("items_invalid", rule))?;
    let mut inputs: Vec<ItemInput> = Vec::new();
    for (index, value) in listed.iter().enumerate() {
        let id = value["id"].as_str().filter(|id| !id.is_empty());
        let id = id.map_or_else(|| format!("{}번째", index + 1), str::to_owned);
        let mut value = value.clone();
        for field in SERVER_FILLS {
            if value
                .as_object_mut()
                .and_then(|by| by.remove(field))
                .is_some()
            {
                problems.push(format!("{id} 일감의 {field}은 서버가 채워요. 빼 주세요."));
            }
        }
        problems.extend(items::missing_results(&value));
        let input = match serde_json::from_value::<ItemInput>(value) {
            Ok(input) => input,
            Err(error) => {
                problems.push(format!("{id} 일감을 읽을 수 없어요. {error}"));
                continue;
            }
        };
        if let Err(error) = named(&format!("{parent}-{}", input.id)) {
            problems.push(said(&error));
        }
        if inputs.iter().any(|by| by.id == input.id) {
            problems.push(taken(&id));
        }
        if input.acceptance.is_empty() {
            problems.push(format!("{id} 일감에 완료 기준이 없어요."));
        }
        let files = input.input.get("target_files");
        if files.is_none_or(|files| files.as_array().is_some_and(Vec::is_empty)) {
            problems.push(format!("{id} 일감에 고칠 파일(target_files)이 없어요."));
        } else if let Err(error) = items::target_files(&json!(input.input)) {
            problems.push(format!("{id} 일감: {}", said(&error)));
        }
        inputs.push(input);
    }
    Ok(inputs)
}

fn taken(id: &str) -> String {
    format!("{id} 일감이 이미 있어요. 다른 id를 쓰세요.")
}

fn graph(parent: &str, inputs: &[ItemInput], live: &[&Child]) -> Result<()> {
    let added = inputs.iter().map(|by| format!("{parent}-{}", by.id));
    let known: BTreeSet<_> = live.iter().map(|by| by.id.clone()).chain(added).collect();
    let kept = live.iter().map(|by| {
        let needs = by.depends_on.iter().filter(|id| known.contains(*id));
        let needs = needs.map(|id| place(parent, id).to_owned()).collect();
        (place(parent, &by.id).to_owned(), needs)
    });
    let added = inputs
        .iter()
        .map(|by| (by.id.clone(), by.depends_on.clone()));
    items::acyclic(&kept.chain(added).collect())
}

fn covered(rules: &[Criterion], holders: &[(&str, &Criterion)], problems: &mut Vec<String>) {
    let mut missing = Vec::new();
    let mut shared = BTreeSet::new();
    for rule in rules {
        let same = |by: &&(&str, &Criterion)| by.1.id == rule.id;
        let exact = |by: &(&str, &Criterion)| plain(&by.1.text) == plain(&rule.text);
        let (kept, changed): (Vec<_>, Vec<_>) =
            holders.iter().filter(same).copied().partition(exact);
        let id = &rule.id;
        if !changed.is_empty() {
            problems.push(format!(
                "완료 기준 {id}의 글이 이슈와 달라요. 그대로 옮기세요."
            ));
        } else if kept.is_empty() {
            missing.push(id.as_str());
        }
        if kept.len() > 1 {
            let by: Vec<_> = kept.iter().map(|by| by.0).collect();
            problems.push(doubled(id, &by));
            shared.insert(plain(&rule.text));
        }
    }
    if !missing.is_empty() {
        let missing = missing.join(", ");
        problems.push(format!("이슈의 완료 기준 {missing}를 맡은 일감이 없어요."));
    }
    let mut texts: BTreeMap<String, Vec<&(&str, &Criterion)>> = BTreeMap::new();
    for holder in holders {
        texts.entry(plain(&holder.1.text)).or_default().push(holder);
    }
    for (_, by) in texts.iter().filter(|(text, _)| !shared.contains(*text)) {
        let owners: BTreeSet<_> = by.iter().map(|by| by.0).collect();
        if owners.len() > 1 {
            problems.push(doubled(&by[0].1.id, &Vec::from_iter(owners)));
        }
    }
}

fn doubled(id: &str, owners: &[&str]) -> String {
    let owners = owners.join(", ");
    format!("완료 기준 {id}를 {owners}가 같이 맡았어요. 하나에만 넣으세요.")
}

async fn build(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    open: &Open,
    (written, design): (&Value, &str),
    mut problems: Vec<String>,
    actor: &str,
) -> Result<Option<Family>> {
    let parent = &*open.item.id;
    let again = !open.children.is_empty();
    let inputs = read(parent, written, &mut problems)?;
    if written.as_array().is_some_and(Vec::is_empty) && !again {
        return Ok(None);
    }
    let count = written.as_array().map_or(0, Vec::len);
    if again && count > MOST {
        problems.push(format!("일감은 1~10개로 나누세요. 지금은 {count}개예요."));
    } else if !again && !(2..=MOST).contains(&count) {
        problems.push(format!(
            "일감은 2~10개로 나누세요. 나눌 필요가 없으면 []를 내세요. 지금은 {count}개예요."
        ));
    }
    let live: Vec<_> = live(open).collect();
    if inputs.len() == count
        && let Err(error) = graph(parent, &inputs, &live)
    {
        problems.push(said(&error));
    }
    let name = |id: &str| format!("{parent}-{id}");
    let cancelled = |id: &str| {
        let child = open.child(id);
        child.is_some_and(|child| child.status == ItemStatus::Cancelled)
    };
    let names: Vec<_> = inputs.iter().map(|input| name(&input.id)).collect();
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT id FROM project_items WHERE project_id = $1 AND id = ANY($2)")
            .bind(&open.item.project_id)
            .bind(&names)
            .fetch_all(&mut *conn)
            .await?;
    let known = stored.iter().filter(|id| !cancelled(id));
    problems.extend(known.map(|id| taken(place(parent, id))));
    let held = live.iter().flat_map(|child| {
        let rules = child.acceptance.iter();
        let rules = rules.filter(|by| {
            let moved = |rule: &Criterion| rule.id == by.id && plain(&rule.text) != plain(&by.text);
            !open.case.spec.acceptance.iter().any(moved)
        });
        rules.map(|rule| (place(parent, &child.id), rule))
    });
    let added = inputs.iter().flat_map(|input| {
        let rules = input.acceptance.iter();
        rules.map(|rule| (&*input.id, rule))
    });
    let holders: Vec<_> = held.chain(added).collect();
    covered(&open.case.spec.acceptance, &holders, &mut problems);
    for child in &live {
        let left = child.depends_on.iter().filter(|id| {
            let gone = open.child(id);
            let gone = gone.is_some_and(|by| by.status == ItemStatus::Cancelled && !by.released);
            gone && child.status != ItemStatus::Done && !names.contains(id)
        });
        for id in left {
            let (id, child) = (place(parent, id), place(parent, &child.id));
            problems.push(format!(
                "{child} 일감이 취소한 {id} 일감을 기다려요. {id}를 목록에 다시 넣거나 {child}를 취소하세요."
            ));
        }
    }
    if !problems.is_empty() {
        let mut seen = BTreeSet::new();
        problems.retain(|problem| seen.insert(problem.clone()));
        return Err(invalid("items_invalid", problems.join("\n")));
    }
    sqlx::query(
        "DELETE FROM project_item_deps e USING project_items c
         WHERE c.project_id = $1 AND c.id = ANY($2) AND e.item_uid = c.uid",
    )
    .bind(&open.item.project_id)
    .bind(&names)
    .execute(&mut *conn)
    .await?;
    let current = open.project.definition(conn).await?;
    let skip: Vec<_> = current
        .splitter()
        .map(|stage| stage.id.clone())
        .into_iter()
        .collect();
    let mut left = inputs;
    let mut made = Vec::new();
    while !left.is_empty() {
        let here = |id: &String| made.contains(id) || live.iter().any(|by| by.id == *id);
        let ready = |input: &ItemInput| input.depends_on.iter().all(|id| here(&name(id)));
        let (next, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(ready);
        if next.is_empty() {
            return Err(invalid("dependency_cycle", "앞선 일감이 서로를 기다려요."));
        }
        left = rest;
        for mut input in next {
            input.id = name(&input.id);
            for need in &mut input.depends_on {
                *need = name(need);
            }
            let results = std::mem::take(&mut input.required_results).into_iter();
            input.required_results = results.map(|(id, text)| (name(&id), text)).collect();
            let from = match design {
                "" => format!("원래 일감: {parent}"),
                design => format!("원래 일감: {parent} · 설계서: {design}"),
            };
            input.body = format!("{}\n\n{from}", input.body.trim_end())
                .trim_start()
                .to_owned();
            input.repo.clone_from(&open.item.repo);
            input.issue_number = open.item.issue_number;
            input.priority = open.item.priority;
            input.skip.clone_from(&skip);
            let id = input.id.clone();
            if cancelled(&id) {
                revive(conn, workspaces, open, input, actor).await?;
            } else {
                items::add(conn, &open.project, input, actor, false).await?;
            }
            made.push(id);
        }
    }
    let children: Vec<_> = live
        .iter()
        .map(|child| child.id.clone())
        .chain(made)
        .collect();
    let outside = open.needs.iter().filter(|id| open.child(id).is_none());
    let needs: BTreeSet<_> = outside.chain(&children).cloned().collect();
    let needs = Vec::from_iter(needs);
    items::depend(conn, &open.item, true, &needs).await?;
    Ok(Some(Family { children, needs }))
}

async fn revive(
    conn: &mut PgConnection,
    workspaces: &Workspaces,
    parent: &Open,
    input: ItemInput,
    actor: &str,
) -> Result<()> {
    items::valid(conn, &parent.project, &input).await?;
    let uid = items::uid(conn, &parent.project.id, &input.id).await?;
    let mut child = open(conn, uid, true, workspaces).await?;
    let written = json!({"changes": input});
    items::depend(conn, &child.item, true, &input.depends_on).await?;
    record(conn, child.item.at(), "item_changed", actor, written).await?;
    let started = child.item.pipeline_revision_id.is_some();
    let item = &mut child.item;
    item.title = input.title;
    item.spec = Spec {
        body: input.body,
        acceptance: input.acceptance,
        input: Value::Object(input.input),
        skip: input.skip,
    };
    item.level = input.level;
    item.priority = input.priority;
    item.status = [ItemStatus::Draft, ItemStatus::Running][usize::from(started)];
    item.status_reason = None;
    item.revision += 1;
    child.case.reopen().ok();
    child.save(conn, actor).await?;
    if started {
        let mut child = child.repinned(conn, workspaces, "다시 나누기").await?;
        child.replan(NO_SEAT);
        child.save(conn, actor).await?;
    }
    Ok(())
}

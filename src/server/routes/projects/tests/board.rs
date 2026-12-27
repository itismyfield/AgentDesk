use std::collections::BTreeSet;

use futures::future::BoxFuture;
use sqlx::postgres::PgListener;

use super::*;
use crate::config::TestEnvVarGuard;
use crate::config::test_env_lock::acquire_shared_test_env_lock;
use crate::db::pg_wire_proxy::PgWireProxy;
use crate::github::GitHubAdapter;
use crate::github::sync::sync_projects_with_adapter;
use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

const CARD: [&str; 17] = [
    "agent",
    "board_stage",
    "id",
    "issue",
    "labels",
    "pending",
    "phases",
    "pinned_pipeline_revision",
    "priority",
    "project_id",
    "pull_request",
    "revision",
    "stage_entered_at",
    "status",
    "title",
    "updated_at",
    "waiting",
];

#[derive(Default)]
struct Delay {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

struct Hub<F>(F, Option<Delay>);

impl<F: Fn(&str, &dyn Fn(&str) -> String) -> Value + Send + Sync> GitHubAdapter for Hub<F> {
    fn is_available(&self) -> bool {
        true
    }

    fn run(&self, _: &[&str]) -> Result<String, String> {
        Err("projects are read through GraphQL".to_owned())
    }

    fn run_async<'a>(
        &'a self,
        args: Vec<String>,
        _: Duration,
        _: String,
    ) -> BoxFuture<'a, Result<String, String>> {
        let field = |name: &str| {
            let mut args = args.iter();
            let found = args.find_map(|by| by.strip_prefix(&format!("{name}=")));
            found.unwrap_or_default().to_owned()
        };
        let answer = match (self.0)(&field("query"), &field) {
            Value::Null => Err("GitHub is away".to_owned()),
            data => Ok(json!({"data": data}).to_string()),
        };
        let delay = self
            .1
            .as_ref()
            .filter(|_| field("query").contains("resource("));
        Box::pin(async move {
            if let Some(delay) = delay {
                delay.started.notify_one();
                delay.release.notified().await;
            }
            answer
        })
    }
}

fn child(number: i64) -> Value {
    json!({
        "number": number, "title": format!("일 {number}"), "body": "## DoD\n- [ ] 된다",
        "state": "OPEN", "repository": {"nameWithOwner": "Owner/Repo"},
        "labels": {"nodes": [{"name": "priority:P1"}, {"name": "agent:lab-agent"}]},
        "assignees": {"nodes": [{"login": "someone"}]},
        "closedByPullRequestsReferences": {"nodes": []}, "mentions": {"nodes": []},
        "comments": {"nodes": [], "pageInfo": {"hasPreviousPage": false, "startCursor": null}},
        "timelineItems": {"nodes": []}})
}

fn page(children: &[Value], after: &str) -> Value {
    let from: usize = after.parse().unwrap_or(0);
    let to = children.len().min(from + 50);
    let info = json!({"hasNextPage": to < children.len(), "endCursor": to.to_string()});
    let listed = json!({"pageInfo": info, "nodes": children[from..to]});
    let issue = json!({"title": "묶음", "state": "OPEN", "subIssues": listed});
    json!({"repository": {"issue": issue}})
}

fn seqs(items: &Value) -> Vec<&str> {
    let items = items.as_array().unwrap().iter();
    items.map(|item| item["id"].as_str().unwrap()).collect()
}

impl Site {
    async fn project(&self, id: &str, name: &str) {
        let project = json!({"id": id, "workspace_id": "lab", "name": id, "status": "active"});
        let body = json!({"project": project, "pipeline": pipeline(name)});
        self.done("POST", "/projects", body).await;
    }

    async fn sql(&self, change: &'static str) -> u64 {
        let changed = sqlx::query(change).execute(&self.pool).await.unwrap();
        changed.rows_affected()
    }

    async fn umbrella(&self) {
        self.project("code", "checked").await;
        self.sql("UPDATE projects SET repo = 'owner/repo', umbrella_issue = 1")
            .await;
    }

    async fn synced(&self, children: &[Value]) {
        let read = |_: &str, field: &dyn Fn(&str) -> String| page(children, &field("after"));
        self.hub(read).await;
    }

    async fn hub(&self, answer: impl Fn(&str, &dyn Fn(&str) -> String) -> Value + Send + Sync) {
        let workspaces = &self.config.workspaces;
        sync_projects_with_adapter(&self.pool, workspaces, None, &Hub(answer, None)).await;
    }

    async fn add(&self, id: &str) {
        let item = json!({
            "id": id, "title": id, "priority": "1", "acceptance": [{"id": "done", "text": "된다"}]});
        self.done("POST", "/projects/code/items", item).await;
    }

    async fn item(&self, id: &str) -> Value {
        let path = format!("/projects/code/items/{id}");
        self.get(&path).await["item"].take()
    }

    async fn pages(&self, query: &str) -> Vec<Value> {
        self.pages_after(query, String::new()).await
    }

    async fn pages_after(&self, query: &str, mut cursor: String) -> Vec<Value> {
        let mut items = Vec::new();
        loop {
            let path = format!("/projects/code/items?{query}{cursor}");
            let mut page = self.get(&path).await;
            items.append(page["items"].as_array_mut().unwrap());
            match page["next_cursor"].as_str() {
                Some(next) => cursor = format!("&cursor={next}"),
                None => return items,
            }
        }
    }

    async fn finish(&self, id: &str, stage: &str, report: Value) {
        let path = format!("/projects/code/items/{id}/runs");
        let run = self.done("POST", &path, json!({"stage": stage})).await;
        let path = format!(
            "/project-runs/{}/result",
            run["run"]["id"].as_str().unwrap()
        );
        self.done("POST", &path, json!({"report": report})).await;
    }

    async fn coord(&self) {
        for stage in ["make", "check", "ship"] {
            let path = format!("/projects/code/stages/{stage}/owner");
            self.done("PUT", &path, json!({"owner": "coord", "reason": "시험"}))
                .await;
        }
    }

    async fn listen(&self) -> PgListener {
        let mut listener = PgListener::connect_with(&self.pool).await.unwrap();
        listener.listen("adk_dashboard").await.unwrap();
        listener
    }

    async fn heard(&self, listener: &mut PgListener) -> Vec<Value> {
        self.sql("SELECT pg_notify('adk_dashboard', '\"end\"')")
            .await;
        let mut heard = Vec::new();
        loop {
            let next = await_within(listener.recv(), WAIT_CAP).await.unwrap();
            match serde_json::from_str(next.payload()).unwrap() {
                Value::String(_) => return heard,
                event => heard.push(event),
            }
        }
    }
}

#[tokio::test]
async fn sub_issue_pages_beyond_one_hundred_all_become_items_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    let children: Vec<_> = (2..122).map(child).collect();
    site.synced(&children).await;
    let items = site.pages("limit=50").await;
    let ids: BTreeSet<_> = items.iter().map(|item| item["id"].to_string()).collect();
    assert_eq!((items.len(), ids.len()), (120, 120));
    let keys: Vec<_> = items[0].as_object().unwrap().keys().collect();
    assert_eq!(keys, CARD);
    let last = items.iter().find(|item| item["id"] == "issue-121").unwrap();
    let issue = json!({
        "repo": "owner/repo", "number": 121, "title": "일 121", "state": "open",
        "url": "https://github.com/owner/repo/issues/121", "assignees": ["someone"]});
    assert_eq!(last["issue"], issue);
    assert_eq!(last["labels"], json!(["agent:lab-agent", "priority:P1"]));
    assert_eq!(last["agent"], json!({"id": "lab-agent", "working": false}));
    let shown = site.get("/projects/code").await["project"].take();
    assert_eq!(shown["umbrella_issue"]["title"], "묶음");
    assert_eq!(shown["counts"]["total"], 120);
    site.close().await;
}

#[tokio::test]
async fn synced_issue_reserves_only_unchecked_completion_criteria_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    let mut first = child(7);
    first["body"] = json!("## DoD\n- [x] 끝남\n- [ ] 남음");
    let mut second = child(8);
    second["body"] = json!("## DoD\n- [X] 끝남");
    site.synced(&[first.clone(), second.clone()]).await;
    assert_eq!(
        site.item("issue-7").await["acceptance"],
        json!([{"id":"dod-2","text":"남음"}])
    );
    assert_eq!(site.item("issue-8").await["status"], "draft");
    let rejected = site
        .send(
            "POST",
            "/projects/code/items/issue-8/runs",
            json!({"stage":"make"}),
        )
        .await;
    rejected.refused(409, "stage_not_ready");
    let body = "요약\n\n진행 10개 중 9개 끝남\n\n## 왜 하나요\n이유\n\n## 무엇이 달라지나요\n- 변화\n\n## 완료 기준\n- [x] 끝남\n- [ ] 남음\n\n<details>\n<summary>자세한 내용</summary>\n\n### 기준 2 원문\n```text\n남은 조건을 모두 지킨다\n```\n\n</details>";
    first["body"] = json!(body);
    site.synced(&[first.clone(), second.clone()]).await;
    let changed = body.replace("9개 끝남", "10개 끝남");
    first["body"] = json!(changed);
    site.synced(&[first.clone(), second.clone()]).await;
    let item = site.item("issue-7").await;
    assert_eq!(item["body"], changed);
    assert_eq!(
        item["acceptance"],
        json!([{"id":"dod-2","text":"남은 조건을 모두 지킨다"}])
    );
    site.synced(&[first.clone(), second.clone()]).await;
    assert_eq!(site.item("issue-7").await["revision"], item["revision"]);
    first["body"] = json!(changed.replace("기준 2 원문", "기준 9 원문"));
    second["body"] = json!("## DoD\n- [ ] 새 작업");
    site.synced(&[first.clone(), second.clone()]).await;
    let retained = site.item("issue-7").await;
    assert_eq!(retained["acceptance"], item["acceptance"]);
    assert_eq!(retained["body"], item["body"]);
    assert_eq!(
        site.item("issue-8").await["acceptance"][0]["text"],
        "새 작업"
    );
    let error = site.get("/projects/code/items").await["sources"]["github"]["error"].take();
    assert_eq!(error["reason"], "github_sync_failed");
    assert!(
        error["message"].as_str().unwrap().contains("#7 18줄"),
        "{error}"
    );
    first["body"] = json!(changed.replace("[ ]", "[X]"));
    site.synced(&[first, second]).await;
    assert_eq!(
        site.get("/projects/code/items").await["sources"]["github"]["status"],
        "ok"
    );
    assert_eq!(site.item("issue-7").await["status"], "draft");
    assert_eq!(site.item("issue-7").await["acceptance"], json!([]));
    site.close().await;
}

#[tokio::test]
async fn sync_keeps_written_criteria_when_the_issue_has_no_dod_section_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    let mut issue = child(7);
    issue["body"] = json!("### 완료 기준\n- [ ] 된다");
    site.synced(&[issue.clone()]).await;
    let revision = site.item("issue-7").await["revision"].take();
    let written = json!([{"id": "queries", "text": "쿼리 3개 이하"}]);
    let body = json!({"expected_revision": revision, "acceptance": written});
    site.done("PATCH", "/projects/code/items/issue-7", body)
        .await;
    site.synced(&[issue]).await;
    let item = site.item("issue-7").await;
    assert_eq!(
        (&item["acceptance"], &item["status"]),
        (&written, &json!("ready"))
    );
    site.close().await;
}

#[tokio::test]
async fn a_hold_without_a_condition_asks_a_person_before_any_work_starts_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    site.synced(&[child(7)]).await;
    let path = "/projects/code/items/issue-7/waiting";
    let hold = async |waiting: Value| {
        let revision = site.item("issue-7").await["revision"].take();
        let body = json!({"expected_item_revision": revision, "waiting": waiting});
        site.send("PUT", path, body).await
    };
    let start = async || {
        let stage = json!({"stage": "make"});
        site.send("POST", "/projects/code/items/issue-7/runs", stage)
            .await
    };
    let unconditional = json!({"reason": "blocked", "text": "열쇠가 없다"});
    hold(unconditional.clone())
        .await
        .refused(422, "waiting_condition_required");
    let item = site.item("issue-7").await;
    assert_eq!(
        (&item["status"], &item["waiting"]),
        (&json!("needs_decision"), &Value::Null)
    );
    start().await.refused(409, "stage_not_ready");
    hold(unconditional).await.refused(409, "item_running");
    let runs = site.get("/project-runs").await["runs"].take();
    assert_eq!(runs.as_array().unwrap().len(), 1);
    let ask = &runs[0]["input"]["ask"];
    assert!(ask["question"].as_str().unwrap().contains("열쇠가 없다"));
    let id = runs[0]["id"].as_str().unwrap().parse().unwrap();
    let answer = ask["options"][0]["key"].as_str().unwrap();
    let workspaces = &site.config.workspaces;
    crate::db::projects::runs::choose(&site.pool, workspaces, id, answer, None, "시험")
        .await
        .unwrap();
    assert!(start().await.status.is_success());
    site.close().await;
}

#[tokio::test]
async fn a_hold_without_a_condition_leaves_the_active_hold_in_place_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    site.synced(&[child(7)]).await;
    let hold = async |waiting: Value| {
        let revision = site.item("issue-7").await["revision"].take();
        let body = json!({"expected_item_revision": revision, "waiting": waiting});
        site.send("PUT", "/projects/code/items/issue-7/waiting", body)
            .await
    };
    let condition = json!({"kind": "after", "at": "2099-01-01T00:00:00Z"});
    let active = json!({"reason": "blocked", "text": "배포 대기", "condition": condition});
    assert!(hold(active).await.status.is_success());
    let before = site.item("issue-7").await;
    hold(json!({"reason": "blocked", "text": "메모"}))
        .await
        .refused(409, "stage_not_ready");
    let after = site.item("issue-7").await;
    assert_eq!(after["waiting"]["condition"]["kind"], "after");
    assert_eq!(
        (&after["waiting"], &after["status"], &after["revision"]),
        (&before["waiting"], &before["status"], &before["revision"])
    );
    let runs = site.get("/project-runs").await["runs"].take();
    assert_eq!(runs, json!([]));
    site.close().await;
}

async fn design_pipeline(level: &str) -> Site {
    let site = Site::open().await;
    site.project("code", "checked").await;
    let mut definition = design_definition();
    definition["stages"][0]["optional"] = json!(true);
    let save = json!({"definition":definition,"expected_revision":1,"reason":"설계 조건"});
    site.done("PUT", "/projects/code/pipeline", save).await;
    site.coord().await;
    site.add("fix").await;
    change_level(&site, level).await;
    site
}

async fn change_level(site: &Site, level: &str) {
    let patch = json!({"expected_revision":site.item("fix").await["revision"],"level":level});
    site.done("PATCH", "/projects/code/items/fix", patch).await;
}

fn design_definition() -> Value {
    let mut definition = pipeline("checked");
    let stages = &mut definition["stages"];
    stages[0]["name"] = json!("설계");
    stages[0]["level"] = json!("top");
    stages[1]["level"] = json!("top");
    stages[2]["name"] = json!("구현");
    definition
}

#[tokio::test]
async fn matching_design_reaches_implementation_after_a_level_change_pg() {
    let site = design_pipeline("top").await;
    let path = "/projects/code/items/fix/runs";
    let implement = json!({"stage":"ship"});
    site.send("POST", path, implement.clone())
        .await
        .refused(409, "stage_not_ready");
    site.finish("fix", "make", json!({"status":"pending"}))
        .await;
    let item = site.item("fix").await;
    change_level(&site, "small").await;
    let design = json!({"status":"ok","outputs":{"doc":1}});
    site.finish("fix", "make", design).await;
    let next = site.item("fix").await;
    assert_eq!(seqs(&next["stages"]), ["make", "ship"]);
    assert_eq!(next["board_stage"], "ship");
    let run = site.done("POST", path, implement).await;
    assert_eq!(
        run["run"]["input"]["refs"][0]["run_id"],
        item["stages"][0]["run_id"]
    );
    site.close().await;
}

#[tokio::test]
async fn a_different_level_goes_straight_to_implementation_pg() {
    let site = design_pipeline("small").await;
    assert_eq!(seqs(&site.item("fix").await["stages"]), ["ship"]);
    site.finish("fix", "ship", json!({"status":"pending"}))
        .await;
    change_level(&site, "top").await;
    let built = json!({"status":"ok","outputs":{"done":1}});
    site.finish("fix", "ship", built).await;
    let done = site.item("fix").await;
    assert_eq!(seqs(&done["stages"]), ["ship"]);
    assert_eq!(done["status"], "done");
    site.close().await;
}

#[tokio::test]
async fn a_claimed_design_keeps_its_result_after_a_level_change_pg() {
    use crate::db::projects::runs;

    let site = design_pipeline("top").await;
    let path = "/projects/code/items/fix/runs";
    let run = site.done("POST", path, json!({"stage":"make"})).await;
    change_level(&site, "small").await;
    let uid = site.item("fix").await["uid"].as_str().unwrap().parse();
    let (uid, workspaces) = (uid.unwrap(), &site.config.workspaces);
    runs::plan(&site.pool, workspaces, uid, runs::NO_SEAT, "server")
        .await
        .unwrap();
    let id = run["run"]["id"].as_str().unwrap();
    let path = format!("/project-runs/{id}/result");
    let report = json!({"report":{"status":"ok","outputs":{"doc":1}}});
    let sent = site.done("POST", &path, report).await;
    assert_eq!(sent["accepted"], true);
    assert_eq!(sent["run"]["outcome"], "passed");
    site.close().await;
}

#[tokio::test]
async fn a_claimed_implementation_keeps_a_later_design_out_pg() {
    let site = design_pipeline("small").await;
    let path = "/projects/code/items/fix/runs";
    site.done("POST", path, json!({"stage":"ship"})).await;
    change_level(&site, "top").await;
    site.send("POST", path, json!({"stage":"make"}))
        .await
        .refused(409, "stage_not_ready");
    site.close().await;
}

#[tokio::test]
async fn changing_level_does_not_answer_a_hold_pg() {
    let site = design_pipeline("top").await;
    let revision = site.item("fix").await["revision"].take();
    let waiting = json!({"reason":"blocked","text":"작업을 시작해도 되는지 확인"});
    let body = json!({"expected_item_revision":revision,"waiting":waiting});
    site.send("PUT", "/projects/code/items/fix/waiting", body)
        .await
        .refused(422, "waiting_condition_required");
    change_level(&site, "small").await;
    let (path, implement) = ("/projects/code/items/fix/runs", json!({"stage":"ship"}));
    site.send("POST", path, implement.clone())
        .await
        .refused(409, "stage_not_ready");
    assert_eq!(site.item("fix").await["status"], "needs_decision");
    let runs = site.get("/project-runs").await["runs"].take();
    let id = runs[0]["id"].as_str().unwrap().parse().unwrap();
    let workspaces = &site.config.workspaces;
    crate::db::projects::runs::choose(&site.pool, workspaces, id, "go", None, "시험")
        .await
        .unwrap();
    site.done("POST", path, implement).await;
    site.close().await;
}

#[tokio::test]
async fn a_pipeline_without_stage_levels_still_requires_its_original_inputs_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    let save = json!({"definition":design_definition(),"expected_revision":1,"reason":"설계 조건"});
    let bad = site
        .send("PUT", "/projects/code/pipeline", save)
        .await
        .refused(422, "pipeline_invalid");
    assert_eq!(bad["context"]["problems"][0]["at"], "stages.ship.needs");
    site.coord().await;
    site.add("fix").await;
    let design = json!({"status":"ok","outputs":{"doc":1}});
    site.finish("fix", "make", design).await;
    assert_eq!(site.item("fix").await["board_stage"], "check");
    let judged = json!({"status":"ok","measures":{"score":9}});
    site.finish("fix", "check", judged).await;
    assert_eq!(site.item("fix").await["board_stage"], "ship");
    site.close().await;
}

#[tokio::test]
async fn a_reason_recorded_before_conditions_existed_does_not_stop_work_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    site.coord().await;
    site.add("fix").await;
    site.sql("UPDATE project_items SET hold_reason = 'blocked', hold_text = '예전 글'")
        .await;
    assert_eq!(site.item("fix").await["waiting"]["text"], "예전 글");
    let made = json!({"status": "ok", "outputs": {"doc": 1}});
    site.finish("fix", "make", made).await;
    assert_eq!(site.item("fix").await["board_stage"], "check");
    site.close().await;
}

#[tokio::test]
async fn repository_file_scopes_exclude_only_overlapping_reservations_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    for (id, path) in [
        ("one", "src/a.rs"),
        ("same", "src/A.rs"),
        ("different", "src/b.rs"),
    ] {
        site.done(
            "POST",
            "/projects/code/items",
            json!({
                "id":id,"title":id,"priority":"1","acceptance":[{"id":"done","text":"된다"}],
                "input":{"target_files":[path]}
            }),
        )
        .await;
    }
    let work = json!({"stage":"make"});
    let one = "/projects/code/items/one/runs";
    let same = "/projects/code/items/same/runs";
    let (a, b) = tokio::join!(
        site.send("POST", one, work.clone()),
        site.send("POST", same, work.clone())
    );
    let (first, refused, waiting) = if a.status.is_success() {
        (a, b, same)
    } else {
        (b, a, one)
    };
    refused.refused(409, "stage_not_ready");
    assert!(first.status.is_success());
    let first = first.json();
    site.done("POST", "/projects/code/items/different/runs", work.clone())
        .await;
    let path = format!(
        "/project-runs/{}/result",
        first["run"]["id"].as_str().unwrap()
    );
    site.done(
        "POST",
        &path,
        json!({"report":{"status":"ok","outputs":{"doc":1}}}),
    )
    .await;
    site.done("POST", waiting, work).await;
    site.close().await;
}

#[tokio::test]
async fn an_issue_belongs_to_one_project_by_request_and_by_constraint_pg() {
    let lock = acquire_shared_test_env_lock();
    let away = tempfile::tempdir().unwrap();
    let gh = away.path().join("no-gh");
    let gh = TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_GH_PATH", &gh);
    let site = Site::open().await;
    let make = async |id: &str, repo: &str, umbrella: i64| {
        let project = json!({
            "id": id, "workspace_id": "lab", "name": id, "repo": repo, "umbrella_issue": umbrella});
        let body = json!({"project": project, "pipeline": pipeline("batched")});
        site.send("POST", "/projects", body).await
    };
    assert_eq!(make("code", "Owner/Repo", 1).await.status.as_u16(), 201);
    let taken = make("again", "owner/repo", 1).await;
    let taken = taken.refused(409, "issue_in_other_project");
    assert_eq!(taken["context"]["project_id"], "code");
    make("code", "Owner/Repo", 9)
        .await
        .refused(409, "project_exists");
    make("odd", "Owner/Other", 2)
        .await
        .refused(422, "repo_not_registered");
    assert_eq!(make("docs", "Owner/Repo", 3).await.status.as_u16(), 201);
    let closing = |id: &str, issue: i64| json!({"id": id, "title": id, "repo": "Owner/Repo", "issue_number": issue, "closes_issue": true});
    let add = async |project: &str, item: Value| {
        let path = format!("/projects/{project}/items");
        site.send("POST", &path, item).await
    };
    assert_eq!(add("code", closing("seven", 7)).await.status.as_u16(), 201);
    for (project, issue, owner) in [
        ("docs", 7, "code"),
        ("docs", 1, "code"),
        ("code", 3, "docs"),
    ] {
        let refused = add(project, closing("other", issue)).await;
        let refused = refused.refused(409, "issue_in_other_project");
        assert_eq!(refused["context"]["project_id"], owner);
    }
    make("late", "Owner/Repo", 7)
        .await
        .refused(409, "issue_in_other_project");
    let direct = sqlx::query(
        "INSERT INTO project_items (uid, project_id, id, title, status, repo, issue_number, closes_issue)
         VALUES (gen_random_uuid(), 'docs', 'direct', 'x', 'draft', 'owner/repo', 7, true)",
    );
    let direct = direct.execute(&site.pool).await.unwrap_err();
    assert!(direct.as_database_error().unwrap().is_unique_violation());

    let sync = "/projects/code/sync";
    let accepted = site.send("POST", sync, Value::Null).await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED);
    let away = async || {
        let github = site.get("/projects/code").await["project"]["sources"]["github"].take();
        let seen = (&github["status"], &github["error"]["reason"]);
        match seen == (&json!("unavailable"), &json!("github_unreachable")) {
            true => Ok(()),
            false => Err(github.to_string()),
        }
    };
    poll_within(away, WAIT_CAP, "a failed sync").await.unwrap();
    site.sql("UPDATE projects SET status = 'archived' WHERE id = 'code'")
        .await;
    site.send("POST", sync, Value::Null)
        .await
        .refused(409, "project_archived");
    site.close().await;
    drop((gh, lock));
}

#[tokio::test]
async fn a_failed_middle_page_keeps_items_and_reports_stale_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    let children: Vec<_> = (2..62).map(child).collect();
    let source = async || {
        let page = site.get("/projects/code/items").await;
        let github = &page["sources"]["github"];
        (github["status"].clone(), github["error"]["reason"].clone())
    };
    assert_eq!(
        source().await,
        (json!("unavailable"), json!("not_synced_yet"))
    );
    site.synced(&children).await;
    site.sql("UPDATE projects SET control = 'stopping'").await;
    site.synced(&children).await;
    assert_eq!(source().await, (json!("ok"), Value::Null));
    site.sql("UPDATE projects SET control = 'running'").await;
    site.sql("UPDATE project_items SET pr_from_stage = true, pr_url = 'https://github.com/owner/repo/pull/20', pr_number = 20, pr_state = 'open' WHERE id = 'issue-2'").await;
    let before = site.pages("limit=200").await;
    assert_eq!(
        (before.len(), source().await),
        (60, (json!("ok"), Value::Null))
    );
    site.hub(|query, field| match &*field("after") {
        _ if query.contains("resource(") => json!({"u0":{"url":field("u0"),"state":"MERGED"}}),
        "" => page(
            &[(2..52).map(|_| child(2)).collect(), children.clone()].concat(),
            "",
        ),
        _ => Value::Null,
    })
    .await;
    assert_eq!(site.pages("limit=200").await, before);
    assert_eq!(
        source().await,
        (json!("stale"), json!("github_unreachable"))
    );
    site.hub(|query, field| {
        if query.contains("resource(") {
            json!({"u0":{"url":field("u0"),"state":"MERGED"}})
        } else {
            page(&children, &field("after"))
        }
    })
    .await;
    assert_eq!(
        site.item("issue-2").await["pull_request"]["state"],
        "merged"
    );
    assert_eq!(source().await, (json!("ok"), Value::Null));
    site.close().await;
}

#[tokio::test]
async fn a_sub_issue_taken_off_the_umbrella_leaves_only_what_never_began_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    site.synced(&[child(2), child(3)]).await;
    let mine = json!({"id": "issue-4", "title": "손으로", "repo": "Owner/Repo", "issue_number": 4, "closes_issue": true});
    site.done("POST", "/projects/code/items", mine).await;
    site.synced(&[child(2), child(3), child(4)]).await;
    let made = json!({"status": "ok", "outputs": {"doc": 1}});
    site.finish("issue-2", "make", made).await;
    let revision = site.item("issue-2").await["revision"].take();
    let mut listener = site.listen().await;
    site.synced(&[]).await;
    let mut told = site.heard(&mut listener).await;
    told.retain(|event| event["topic"] == "project_item");
    assert_eq!(seqs(&json!(told)), ["issue-3"]);
    let left = site.pages("limit=50").await;
    assert_eq!(seqs(&json!(left)), ["issue-4", "issue-2"]);
    assert_eq!(left[1]["board_stage"], "check");
    assert_eq!(left[1]["revision"], revision);
    drop(listener);
    site.close().await;
}

#[tokio::test]
async fn unchanged_sync_twice_writes_and_notifies_nothing_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    let mut listener = site.listen().await;
    let mut children: Vec<_> = (2..5).map(child).collect();
    site.synced(&children).await;
    assert!(!site.heard(&mut listener).await.is_empty());
    let before = site.pages("limit=50").await;
    let labels = children[0]["labels"]["nodes"].as_array_mut().unwrap();
    labels.reverse();
    site.synced(&children).await;
    site.synced(&children).await;
    assert_eq!(site.heard(&mut listener).await, Vec::<Value>::new());
    assert_eq!(site.pages("limit=50").await, before);
    children[0]["title"] = json!("새 제목");
    site.synced(&children).await;
    let heard = site.heard(&mut listener).await;
    assert!(!heard.is_empty() && heard.iter().all(|event| event["id"] == "issue-2"));
    drop(listener);
    site.close().await;
}

#[tokio::test]
async fn approval_wait_follows_the_open_decision_of_the_current_run_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    site.add("fix").await;
    let ask = json!({"stage": "make", "question": "배포해도 될까요?",
                     "options": [{"key": "go", "label": "진행"}, {"key": "stop", "label": "중단"}]});
    site.done("POST", "/projects/code/items/fix/ask", ask).await;
    assert_eq!(site.item("fix").await["waiting"], Value::Null);
    let mut listener = site.listen().await;
    let asked = "INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
             target_channel_id, request_ref, idempotency_key, payload_sha256, capability_sha256,
             title, context, stage_run_id)
         SELECT '00000000-0000-0000-0000-000000000007', 'lab-agent', '1', '1', 'D1', 'k', 'p', 'c',
                '#7 만들기: 초안', '', id FROM stage_runs";
    assert_eq!(site.sql(asked).await, 1);
    let approval = json!({
        "reason": "approval", "text": "배포해도 될까요?",
        "decision_request_id": "00000000-0000-0000-0000-000000000007"});
    assert_eq!(site.item("fix").await["waiting"], approval);
    let told = |heard: Vec<Value>| heard.iter().any(|event| event["topic"] == "project_item");
    assert!(told(site.heard(&mut listener).await));
    for (change, back) in [
        (
            "UPDATE stage_runs SET state = 'settled', outcome = 'cancelled'",
            "UPDATE stage_runs SET state = 'reserved', outcome = NULL",
        ),
        (
            "UPDATE decision_requests SET closed_at = NOW(), conclusion = '진행'",
            "UPDATE decision_requests SET closed_at = NULL, conclusion = NULL",
        ),
    ] {
        site.sql(change).await;
        assert_eq!(site.item("fix").await["waiting"], Value::Null, "{change}");
        site.sql(back).await;
        assert_eq!(site.item("fix").await["waiting"], approval);
    }
    site.heard(&mut listener).await;
    let chosen = "INSERT INTO decision_input_events (event_id, kind, source_key, origin,
             requester_agent_id, logical_channel_id, actor_user_id, text_sha256, request_id,
             option_ordinals)
         VALUES (gen_random_uuid(), 'selection', 's', 'o', 'lab-agent', '1', '1', 't',
                 '00000000-0000-0000-0000-000000000007', '{1}')";
    site.sql(chosen).await;
    assert_eq!(site.item("fix").await["waiting"], Value::Null);
    assert!(told(site.heard(&mut listener).await));
    drop(listener);
    site.close().await;
}

#[tokio::test]
async fn recorded_hold_requires_a_condition_and_blocks_until_it_releases_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    site.synced(&[child(7)]).await;
    let path = "/projects/code/items/issue-7/waiting";
    let revision = site.item("issue-7").await["revision"].take();
    let hold = |reason: &str, text: &str, revision: &Value| {
        let waiting = json!({"reason": reason, "text": text, "condition":{"kind":"after","at":"2099-01-01T00:00:00Z"}});
        json!({"expected_item_revision": revision, "waiting": waiting})
    };
    let blocked = hold("blocked", " 열쇠가 없다 ", &revision);
    let bare = Body::from(blocked.to_string());
    let bare = site.raw(Method::PUT, path, false, bare).await;
    bare.refused(403, "actor_required");
    for (body, status, reason) in [
        (
            hold("approval", "x", &revision),
            422,
            "waiting_reason_invalid",
        ),
        (hold("failed", " ", &revision), 422, "waiting_text_length"),
        (
            hold("failed", &"가".repeat(301), &revision),
            422,
            "waiting_text_length",
        ),
        (
            hold("failed", "x", &json!(99)),
            409,
            "item_revision_conflict",
        ),
        (
            json!({"expected_item_revision": revision}),
            400,
            "invalid_body",
        ),
    ] {
        site.send("PUT", path, body).await.refused(status, reason);
    }
    let held = json!({"reason": "blocked", "text": "열쇠가 없다", "decision_request_id": null, "condition":{"kind":"after","at":"2099-01-01T00:00:00Z"}});
    for _ in 0..2 {
        let shown = site.done("PUT", path, blocked.clone()).await;
        assert_eq!(shown["item"]["waiting"], held);
        assert_eq!(
            shown["item"]["revision"],
            json!(revision.as_i64().unwrap() + 1)
        );
    }
    let counted = async || site.get("/projects/code").await["project"]["counts"]["waiting"].take();
    let listed = async || site.pages("waiting=true").await.len();
    assert_eq!((counted().await, listed().await), (json!(1), 1));
    site.send(
        "POST",
        "/projects/code/items/issue-7/runs",
        json!({"stage":"make"}),
    )
    .await
    .refused(409, "stage_not_ready");
    let rev = site.item("issue-7").await["revision"].take();
    site.done("PUT", path, json!({"expected_item_revision":rev,"waiting":{"reason":"blocked","text":"time","condition":{"kind":"after","at":"2000-01-01T00:00:00Z"}}})).await;
    let made = json!({"status": "ok", "outputs": {"doc": 1}});
    site.finish("issue-7", "make", made).await;
    assert_eq!((counted().await, listed().await), (json!(0), 0));
    let revision = site.item("issue-7").await["revision"].take();
    site.done("PUT", path, hold("failed", "안 된다", &revision))
        .await;
    let mut closed = child(7);
    closed["state"] = json!("CLOSED");
    site.synced(&[closed]).await;
    let item = site.item("issue-7").await;
    assert_eq!(
        (&item["waiting"], &item["issue"]["state"]),
        (&Value::Null, &json!("closed"))
    );
    site.sql("UPDATE project_items SET status = 'done'").await;
    let late = hold("failed", "x", &item["revision"]);
    site.send("PUT", path, late)
        .await
        .refused(409, "item_finished");
    site.close().await;
}

#[tokio::test]
async fn holds_follow_the_referenced_release_not_the_reason_text_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    site.add("prerequisite").await;
    site.add("next").await;
    let before = site.item("prerequisite").await;
    let next = site.item("next").await;
    let hold = |uid: &Value, rev: &Value| {
        json!({
            "waiting":{"reason":"blocked","text":"the work is finished","condition":{"kind":"item_released","uid":uid}},
            "expected_item_revision":rev,
        })
    };
    site.done(
        "PUT",
        "/projects/code/items/next/waiting",
        hold(&before["uid"], &next["revision"]),
    )
    .await;
    site.send(
        "PUT",
        "/projects/code/items/prerequisite/waiting",
        hold(&next["uid"], &before["revision"]),
    )
    .await
    .refused(422, "waiting_condition_invalid");
    site.send(
        "POST",
        "/projects/code/items/next/runs",
        json!({"stage":"make"}),
    )
    .await
    .refused(409, "stage_not_ready");
    site.finish(
        "prerequisite",
        "make",
        json!({"status":"ok","outputs":{"doc":1}}),
    )
    .await;
    site.finish(
        "prerequisite",
        "check",
        json!({"status":"ok","measures":{"score":9}}),
    )
    .await;
    site.done(
        "POST",
        "/projects/code/items/next/runs",
        json!({"stage":"make"}),
    )
    .await;
    assert!(site.item("next").await["waiting"].is_null());
    site.close().await;
}

#[tokio::test]
async fn impossible_holds_ask_once_before_any_work_can_begin_pg() {
    use crate::db::projects::runs;
    use uuid::Uuid;

    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    let mut definition = pipeline("checked");
    definition["stages"].as_array_mut().unwrap().push(json!({
        "id":"extra","name":"별도 작업","run":{"tool":"write"},"outputs":{"extra":"data"}
    }));
    site.done(
        "PUT",
        "/projects/code/pipeline",
        json!({"definition":definition,"expected_revision":1,"reason":"병렬 단계"}),
    )
    .await;
    for id in ["prerequisite", "next", "choice", "second", "late"] {
        site.add(id).await;
    }
    let ask = site.done("POST", "/projects/code/items/choice/ask", json!({
        "stage":"make","question":"고르세요","options":[{"key":"go","label":"진행"},{"key":"other","label":"다른 방법"}]
    })).await;
    let request = "00000000-0000-0000-0000-000000000007";
    sqlx::query("INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
        target_channel_id, request_ref,idempotency_key,payload_sha256,capability_sha256,title,context,stage_run_id)
        VALUES ($1,'lab-agent','1','1','D1','k','p','c','고르세요','',$2)")
        .bind(request.parse::<Uuid>().unwrap())
        .bind(ask["run"]["id"].as_str().unwrap().parse::<Uuid>().unwrap())
        .execute(&site.pool).await.unwrap();
    site.sql(
        "INSERT INTO decision_options(request_id,ordinal,label,option_key,detail) VALUES
        ('00000000-0000-0000-0000-000000000007',1,'진행','go',''),
        ('00000000-0000-0000-0000-000000000007',2,'다른 방법','other','')",
    )
    .await;
    let before = site.item("prerequisite").await;
    let released = json!({"kind":"item_released","uid":before["uid"]});
    let decision = json!({"kind":"decision","request_id":request,"option":"go"});
    let hold = async |id: &str, condition: Value| {
        let item = site.item(id).await;
        site.send(
            "PUT",
            &format!("/projects/code/items/{id}/waiting"),
            json!({
                "waiting":{"reason":"blocked","text":"원래 이유","condition":condition},
                "expected_item_revision":item["revision"]
            }),
        )
        .await
    };
    assert!(hold("next", released.clone()).await.status.is_success());
    assert!(hold("second", decision.clone()).await.status.is_success());
    site.done(
        "POST",
        "/projects/code/items",
        json!({
            "id":"delayed","title":"선행 미완료","priority":"1","depends_on":["choice"],
            "acceptance":[{"id":"done","text":"된다"}]
        }),
    )
    .await;
    assert!(hold("delayed", released.clone()).await.status.is_success());
    site.done(
        "POST",
        "/projects/code/items/prerequisite/actions",
        json!({"action":"cancel","reason":"취소"}),
    )
    .await;
    site.sql(
        "INSERT INTO decision_input_events(event_id,kind,source_key,origin,requester_agent_id,
        logical_channel_id,actor_user_id,text_sha256,request_id,option_ordinals)
        VALUES(gen_random_uuid(),'selection','s','o','lab-agent','1','1','t',
               '00000000-0000-0000-0000-000000000007','{2}')",
    )
    .await;
    assert!(
        runs::choose(
            &site.pool,
            &site.config.workspaces,
            ask["run"]["id"].as_str().unwrap().parse().unwrap(),
            "other",
            None,
            "person"
        )
        .await
        .unwrap()
        .0
    );
    for condition in [released, decision] {
        hold("late", condition)
            .await
            .refused(422, "waiting_condition_invalid");
    }
    let seat = runs::Seat {
        seat: true,
        load: &|_, _, _| Ok(0),
        ..runs::NO_SEAT
    };
    let delayed = site.item("delayed").await;
    let delayed_uid = delayed["uid"].as_str().unwrap().parse().unwrap();
    assert!(
        runs::plan(
            &site.pool,
            &site.config.workspaces,
            delayed_uid,
            seat,
            "server"
        )
        .await
        .unwrap()
        .1
        .is_empty()
    );
    assert!(!site.item("delayed").await["waiting"]["condition"].is_null());

    for (id, awaited) in [("next", "prerequisite"), ("second", "고르세요")] {
        let item = site.item(id).await;
        let uid = item["uid"].as_str().unwrap().parse().unwrap();
        let claim = format!("/projects/code/items/{id}/runs");
        if id == "second" {
            site.send("POST", &claim, json!({"stage":"make"}))
                .await
                .refused(409, "stage_not_ready");
        }
        for _ in 0..2 {
            let (_, started) = runs::plan(&site.pool, &site.config.workspaces, uid, seat, "server")
                .await
                .unwrap();
            assert!(started.is_empty());
            let shown = site.item(id).await;
            assert!(shown["waiting"].is_null());
            let listed = site.get("/project-runs").await;
            let ours: Vec<_> = listed["runs"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|run| run["item_uid"] == item["uid"])
                .collect();
            assert_eq!(ours.len(), 1);
            let question = ours[0];
            assert_eq!(
                (question["kind"].as_str(), question["state"].as_str()),
                (Some("ask"), Some("reserved"))
            );
            let asked = question["input"]["ask"]["question"].as_str().unwrap();
            assert!(asked.contains("원래 이유") && asked.contains(awaited));
        }
        site.send("POST", &claim, json!({"stage":"make"}))
            .await
            .refused(409, "stage_not_ready");
        let listed = site.get("/project-runs").await;
        let question = listed["runs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|run| run["item_uid"] == item["uid"])
            .unwrap();
        assert!(
            runs::choose(
                &site.pool,
                &site.config.workspaces,
                question["id"].as_str().unwrap().parse().unwrap(),
                "go",
                None,
                "person"
            )
            .await
            .unwrap()
            .0
        );
        site.done("POST", &claim, json!({"stage":"make"})).await;
    }
    site.finish("choice", "make", json!({"status":"ok","outputs":{"doc":1}}))
        .await;
    site.finish(
        "choice",
        "check",
        json!({"status":"ok","measures":{"score":9}}),
    )
    .await;
    assert!(
        runs::plan(
            &site.pool,
            &site.config.workspaces,
            delayed_uid,
            seat,
            "server"
        )
        .await
        .unwrap()
        .1
        .is_empty()
    );
    let delayed = site.item("delayed").await;
    assert!(delayed["waiting"].is_null());
    assert_eq!(delayed["status"], "needs_decision");
    site.close().await;
}

#[tokio::test]
async fn a_hold_ends_when_its_decision_is_answered_without_a_selection_event_pg() {
    use crate::db::projects::runs;
    use uuid::Uuid;

    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    site.add("choice").await;
    site.add("next").await;
    let ask = json!({"stage": "make", "question": "고르세요", "options": [
        {"key": "go", "label": "진행"}, {"key": "other", "label": "다른 방법"}]});
    let ask = site
        .done("POST", "/projects/code/items/choice/ask", ask)
        .await;
    let run: Uuid = ask["run"]["id"].as_str().unwrap().parse().unwrap();
    let request = "00000000-0000-0000-0000-000000000007";
    site.sql(
        "INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
             target_channel_id, request_ref, idempotency_key, payload_sha256, capability_sha256,
             title, context, stage_run_id)
         SELECT '00000000-0000-0000-0000-000000000007', 'lab-agent', '1', '1', 'D1', 'k', 'p', 'c',
                '고르세요', '', id FROM stage_runs",
    )
    .await;
    site.sql(
        "INSERT INTO decision_options (request_id, ordinal, label, option_key, detail) VALUES
             ('00000000-0000-0000-0000-000000000007', 1, '진행', 'go', ''),
             ('00000000-0000-0000-0000-000000000007', 2, '다른 방법', 'other', '')",
    )
    .await;
    let revision = site.item("next").await["revision"].take();
    let condition = json!({"kind": "decision", "request_id": request, "option": "go"});
    let hold = json!({"expected_item_revision": revision, "waiting": {
        "reason": "blocked", "text": "결정을 기다린다", "condition": condition}});
    site.done("PUT", "/projects/code/items/next/waiting", hold)
        .await;
    let start = async || {
        let stage = json!({"stage": "make"});
        site.send("POST", "/projects/code/items/next/runs", stage)
            .await
    };
    start().await.refused(409, "stage_not_ready");
    let workspaces = &site.config.workspaces;
    runs::choose(&site.pool, workspaces, run, "go", None, "시험")
        .await
        .unwrap();
    assert!(start().await.status.is_success());
    assert!(site.item("next").await["waiting"].is_null());
    site.close().await;
}

#[tokio::test]
async fn board_lists_parallel_review_and_ci_once_after_implementation_pg() {
    use crate::db::projects::runs::{NO_SEAT, Seat, plan};

    let site = Site::open().await;
    let mut definition = pipeline("checked");
    definition["stages"][1]["id"] = json!("review");
    let mut ci = definition["stages"][1].clone();
    ci["id"] = json!("ci");
    definition["stages"].as_array_mut().unwrap().insert(2, ci);
    let project = json!({"id":"code","workspace_id":"lab","name":"code","status":"active"});
    site.done(
        "POST",
        "/projects",
        json!({"project":project,"pipeline":definition}),
    )
    .await;
    site.done(
        "PUT",
        "/projects/code/stages/make/owner",
        json!({"owner":"coord","reason":"시험"}),
    )
    .await;
    site.add("fix").await;
    site.finish("fix", "make", json!({"status":"ok","outputs":{"doc":1}}))
        .await;
    let ready = site.item("fix").await;
    assert_eq!(ready["phases"][0]["kind"], "seat");
    site.done(
        "PUT",
        "/projects/code/stages/review/owner",
        json!({"owner":"coord","reason":"시험"}),
    )
    .await;
    assert_eq!(site.item("fix").await["phases"][0]["kind"], "coord");
    site.done(
        "POST",
        "/projects/code/items/fix/runs",
        json!({"stage":"review"}),
    )
    .await;
    let uid = ready["uid"].as_str().unwrap().parse().unwrap();
    let seat = Seat {
        seat: true,
        ..NO_SEAT
    };
    plan(&site.pool, &site.config.workspaces, uid, seat, "시험")
        .await
        .unwrap();
    site.sql(r#"UPDATE stage_runs SET state='started', started_at=now(),
        verdict='{"report":{"status":"pending","reason":"CI required가 도는 중입니다."}}' WHERE stage_id='ci'"#)
        .await;
    assert_eq!(site.item("fix").await["board_stage"], "review");
    site.sql("UPDATE project_items SET board_stage='make'")
        .await;
    let item = site.item("fix").await;
    assert_eq!(item["board_stage"], "review");
    assert_eq!(
        item["phases"],
        json!([
            {"stage":"review","kind":"reviewing","round":1},
            {"stage":"ci","kind":"checking","round":1}
        ])
    );
    let cards = site.pages("board_stage=review").await;
    assert_eq!(cards.len(), 1);
    assert_eq!(item["priority"], "1");
    assert_eq!(cards[0]["priority"], item["priority"]);
    assert_eq!(cards[0]["phases"], item["phases"]);
    assert_eq!(cards[0]["stage_entered_at"], item["stage_entered_at"]);
    assert!(site.pages("board_stage=make").await.is_empty());
    let project = site.get("/projects/code").await;
    assert_eq!(
        project["project"]["stage_counts"],
        json!([{"board_stage":"review","count":1}])
    );
    site.close().await;
}

#[tokio::test]
async fn board_stage_follows_each_engine_transition_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    site.coord().await;
    site.add("fix").await;
    let at = async || {
        let item = site.item("fix").await;
        (
            item["board_stage"].clone(),
            item["stage_entered_at"].clone(),
        )
    };
    let act = async |action: Value| {
        let path = "/projects/code/items/fix/actions";
        site.done("POST", path, action).await;
    };
    let made = json!({"status": "ok", "outputs": {"doc": 1}});
    let judged = json!({"status": "ok", "measures": {"score": 9}});
    let shipped = json!({"status": "ok", "outputs": {"done": {
        "url": "https://github.com/Owner/Repo/pull/12"}}});
    let todo = at().await;
    assert_eq!(todo.0, "$todo");
    site.done(
        "POST",
        "/projects/code/items/fix/runs",
        json!({"stage":"make"}),
    )
    .await;
    let revision = site.item("fix").await["revision"].as_i64().unwrap();
    site.finish("fix", "make", made).await;
    let first = at().await;
    assert_eq!(site.item("fix").await["revision"], revision + 1);
    let stale = json!({"expected_item_revision":revision, "waiting":{"reason":"blocked","text":"이전 칸","condition":{"kind":"after","at":"2099-01-01T00:00:00Z"}}});
    site.send("PUT", "/projects/code/items/fix/waiting", stale)
        .await
        .refused(409, "item_revision_conflict");
    assert!(first.0 == "check" && first.1 != todo.1);
    let waiting = site.item("fix").await;
    assert_eq!(waiting["phases"][0]["kind"], "coord");
    assert!(waiting["stages"][0]["duration_ms"].is_number());
    site.sql("UPDATE project_items SET title = '같은 칸'").await;
    assert_eq!(at().await, first);
    site.finish("fix", "check", judged.clone()).await;
    assert_eq!(at().await.0, "ship");
    let redo = json!({"action": "redo", "stage": "make", "reason": "다시"});
    act(redo).await;
    assert_eq!(at().await.0, "make");
    site.sql("UPDATE project_items SET board_stage = 'ship'")
        .await;
    site.hub(|_, _| Value::Null).await;
    assert_eq!(at().await.0, "make");
    site.finish(
        "fix",
        "make",
        json!({"status":"pending","check_after_s":60}),
    )
    .await;
    let repair = site.item("fix").await;
    assert_eq!(
        repair["phases"][0],
        json!({"stage":"make","kind":"fixing","round":2})
    );
    let pending = json!({"status":"pending","reason":"시험","check_after_s":60});
    site.finish("fix", "make", pending.clone()).await;
    let testing = site.item("fix").await;
    assert_eq!(testing["phases"][0]["kind"], "result");
    assert_ne!(repair["stage_entered_at"], testing["stage_entered_at"]);
    site.finish("fix", "make", pending).await;
    assert_eq!(at().await.1, testing["stage_entered_at"]);
    let remade = json!({"status": "ok", "outputs": {"doc": 2}});
    site.finish("fix", "make", remade).await;
    site.finish("fix", "check", judged).await;
    site.finish("fix", "ship", shipped).await;
    assert_eq!(at().await.0, "$done");
    let again = json!({"action": "redo", "stage": "ship", "reason": "다시"});
    act(again).await;
    assert_eq!(at().await.0, "ship");
    let cancel = json!({"action": "cancel", "reason": "그만"});
    act(cancel).await;
    assert_eq!(at().await.0, "$done");
    act(json!({"action": "reopen", "reason": "다시"})).await;
    assert_eq!(at().await.0, "ship");
    site.close().await;
}

#[tokio::test]
async fn a_failed_item_stays_open_at_the_stage_where_it_stopped_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    for id in ["kept", "broken"] {
        site.add(id).await;
    }
    let ask = json!({"stage": "make", "question": "이어서 할까요?", "options": [
        {"key": "go", "label": "진행"}, {"key": "stop", "label": "중단"}]});
    site.done("POST", "/projects/code/items/broken/ask", ask)
        .await;
    site.sql(
        "UPDATE stage_runs SET state = 'settled', outcome = 'stopped', settled_at = NOW(),
             evidence = '{\"error\": \"결정 기한이 지났어요.\"}'",
    )
    .await;
    site.sql("UPDATE project_items SET status = CASE id WHEN 'kept' THEN 'done' ELSE 'failed' END")
        .await;
    let counts = async || site.get("/projects/code").await["project"]["counts"].take();
    let open = json!({"total": 2, "todo": 0, "active": 0, "done": 1, "waiting": 1, "pending": 0});
    assert_eq!(counts().await, open);
    let listed = site.pages("waiting=true&board_stage=make").await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], "broken");
    assert_eq!(listed[0]["waiting"]["text"], "결정 기한이 지났어요.");
    let cancel = json!({"action": "cancel", "reason": "그만"});
    site.done("POST", "/projects/code/items/broken/actions", cancel)
        .await;
    assert_eq!(counts().await["done"], 2);
    site.close().await;
}

#[tokio::test]
async fn pages_count_every_item_once_while_items_move_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    let project = json!({
        "id": "secret", "workspace_id": "lab", "name": "비공개", "private": true,
        "description": "설명"});
    let body = json!({"project": project, "pipeline": pipeline("checked")});
    site.done("POST", "/projects", body).await;
    site.sql(
        "INSERT INTO project_items (uid, project_id, id, title, status, board_stage, hold_reason, hold_text, hold_condition)
         SELECT gen_random_uuid(), 'code', 'n' || n, 'n', (ARRAY['ready','running','done'])[n % 3 + 1],
                (ARRAY['make','old'])[n % 2 + 1], CASE WHEN n % 5 = 0 THEN 'blocked' END,
                CASE WHEN n % 5 = 0 THEN '이유' END,
                CASE WHEN n % 5 = 0 THEN jsonb_build_object('kind','after','at','2099-01-01T00:00:00Z') END
         FROM generate_series(1, 60) n",
    )
    .await;
    let shown = site.get("/projects/code").await["project"].take();
    let counts =
        json!({"total": 60, "todo": 0, "active": 16, "done": 20, "waiting": 8, "pending": 16});
    assert_eq!(shown["counts"], counts);
    assert_eq!(site.pages("waiting=true&limit=3").await.len(), 8);
    let board = shown["board"].as_array().unwrap().iter();
    let board: Vec<_> = board
        .map(|by| (by["id"].as_str().unwrap(), by["kind"].as_str().unwrap()))
        .collect();
    let kinds = [
        ("$todo", "todo"),
        ("make", "active"),
        ("check", "active"),
        ("ship", "active"),
        ("old", "active"),
        ("$done", "done"),
    ];
    assert_eq!(board, kinds);

    let path = "/projects/code/items?limit=20";
    let mut first = site.get(path).await;
    site.sql("UPDATE project_items SET status = 'done', revision = revision + 1 WHERE id < 'n3'")
        .await;
    site.add("late").await;
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    let mut seen = std::mem::take(first["items"].as_array_mut().unwrap());
    let rest = site.pages_after("limit=20", format!("&cursor={cursor}"));
    seen.extend(rest.await);
    let ids: BTreeSet<_> = seen.iter().map(|item| item["id"].to_string()).collect();
    assert_eq!((seen.len(), ids.len()), (60, 60));
    for (query, reason) in [
        (format!("waiting=true&cursor={cursor}"), "invalid_cursor"),
        ("cursor=x".to_owned(), "invalid_cursor"),
        ("limit=0".to_owned(), "invalid_query"),
        ("stage=make".to_owned(), "invalid_query"),
    ] {
        let path = format!("/projects/code/items?{query}");
        let refused = site.raw(Method::GET, &path, false, Body::empty()).await;
        refused.refused(400, reason);
    }

    site.sql(
        "INSERT INTO project_items (uid, project_id, id, title, status)
        SELECT gen_random_uuid(), 'code', 'n' || n, 'n', 'ready' FROM generate_series(61, 999) n",
    )
    .await;
    let all = site.pages("limit=200").await;
    let ids: BTreeSet<_> = all
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!((all.len(), ids.len()), (1000, 1000));
    let listed = site.get("/projects?limit=1").await;
    assert_eq!(listed["projects"][0]["id"], "secret");
    assert_eq!(listed["projects"][0]["private"], true);
    assert!(listed["projects"][0].get("description").is_none());
    assert_eq!(
        site.get("/projects/secret").await["project"]["description"],
        "설명"
    );
    let next = listed["next_cursor"].as_str().unwrap();
    let next = site.get(&format!("/projects?limit=1&cursor={next}")).await;
    assert_eq!(
        (&next["projects"][0]["id"], &next["next_cursor"]),
        (&json!("code"), &Value::Null)
    );
    site.sql("UPDATE projects SET status = 'archived', workspace_id = 'gone' WHERE id = 'code'")
        .await;
    assert_eq!(
        site.get("/projects").await["projects"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let archived = site
        .get("/projects?status=archived&workspace_id=gone")
        .await;
    assert_eq!(archived["projects"][0]["id"], "code");
    let gone = site.get("/workspaces").await["workspaces"][1].take();
    assert_eq!(gone["id"], "gone");
    assert_eq!(gone["project_count"], 0);
    site.sql("UPDATE projects SET status = 'active' WHERE id = 'code'")
        .await;
    let workspaces = site.get("/workspaces").await["workspaces"].take();
    let workspaces = workspaces.as_array().unwrap().iter();
    let workspaces: Vec<_> = workspaces
        .map(|by| {
            (
                by["id"].as_str().unwrap(),
                by["order"].as_i64().unwrap(),
                by["project_count"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(workspaces, [("lab", 0, 1), ("gone", 1, 1)]);
    site.close().await;
}

#[tokio::test]
async fn only_handed_over_campaign_nodes_join_the_project_board_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    site.add("native").await;
    let campaign = json!({"id": "old", "title": "기존", "status": "active", "round": 1, "nodes": [
        {"id": "moved", "title": "인계", "status": "pending", "stage": "implement", "round": 1},
        {"id": "left", "title": "유지", "status": "pending", "stage": "review", "round": 1}
    ]});
    site.done("POST", "/campaigns", campaign).await;
    let path = "/campaigns?view=summary";
    let nodes = &site.get(path).await["campaigns"][0]["nodes"];
    assert_eq!(seqs(nodes), ["moved", "left"]);
    let items = "/projects/code/items";
    assert_eq!(seqs(&site.get(items).await["items"]), ["native"]);

    let item = json!({"id": nodes[0]["id"], "title": nodes[0]["title"]});
    site.done("POST", items, item).await;
    let page = site.get(items).await;
    assert_eq!(seqs(&page["items"]), ["moved", "native"]);
    assert_eq!(page["items"][0]["title"], "인계");
    let projects = site.get("/projects").await;
    assert_eq!(projects["projects"][0]["counts"]["total"], 2);
    assert_eq!(site.get(path).await["campaigns"][0]["nodes"][1], nodes[1]);
    site.close().await;
}

#[tokio::test]
async fn lists_stay_within_three_queries_on_one_connection_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    site.sql(
        "INSERT INTO projects (id, workspace_id, name, status, pipeline_revision)
         SELECT 'p' || n, 'lab', 'p', 'active', 1 FROM generate_series(1, 199) n",
    )
    .await;
    site.sql(
        "INSERT INTO project_items (uid, project_id, id, title, status, board_stage, labels)
         SELECT gen_random_uuid(), p.id, 'n' || n, 'n', 'running', 'make', '{agent:lab-agent}'
         FROM projects p, generate_series(1, 50) n",
    )
    .await;
    site.sql(
        "INSERT INTO sessions (session_key, agent_id, status, last_heartbeat)
         VALUES ('one', 'lab-agent', 'turn_active', NOW())",
    )
    .await;
    site.sql("ALTER TABLE campaigns RENAME TO legacy_campaigns")
        .await;
    for (path, rows) in [
        ("/projects?limit=200", "projects"),
        ("/projects/code/items", "items"),
    ] {
        let proxy = PgWireProxy::start(&site.db.database_url, Duration::ZERO).await;
        let mut state = site.state.clone();
        state.pg_pool = Some(proxy.pool(4));
        let app = domains::admin::router(state.clone()).with_state(state);
        let request = Request::builder().uri(path);
        let request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        let request = request.body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let tag = response.headers()[header::ETAG].clone();
        let body = to_bytes(response.into_body(), 1 << 24).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        let cards = body[rows].as_array().unwrap();
        assert_eq!(cards.len(), if rows == "items" { 50 } else { 200 });
        if rows == "items" {
            assert!(cards.iter().all(|card| card["agent"]["working"] == true));
        } else {
            assert!(cards.iter().all(|card| card["counts"]["total"] == 50));
        }
        assert_eq!(proxy.accepted(), 1, "{path}");
        let mut asked = proxy.executions();
        asked.retain(|sql| {
            let verb = sql.split_whitespace().next().unwrap_or_default();
            let verb = verb.trim_end_matches(';').to_ascii_uppercase();
            !matches!(verb.as_str(), "" | "BEGIN" | "ROLLBACK" | "COMMIT" | "SET")
        });
        assert!((1..=3).contains(&asked.len()), "{asked:#?}");
        let request = Request::builder()
            .uri(path)
            .header(header::IF_NONE_MATCH, tag);
        let request = request.header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        let same = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await;
        assert_eq!(same.unwrap().status(), StatusCode::NOT_MODIFIED);
    }
    site.close().await;
}

#[tokio::test]
async fn agent_turn_boundaries_notify_working_pg() {
    let site = Site::open().await;
    let mut listener = site.listen().await;
    let heard = async |listener: &mut PgListener, change: &'static str| {
        site.sql(change).await;
        let heard = site.heard(listener).await.into_iter();
        let heard = heard.map(|event| (event["id"].clone(), event["hint"]["working"].clone()));
        heard.collect::<Vec<_>>()
    };
    let now = |working: bool| vec![(json!("lab-agent"), json!(working))];
    for (change, told) in [
        (
            "INSERT INTO sessions (session_key, agent_id, status, last_heartbeat)
             VALUES ('one', 'lab-agent', 'turn_active', NOW())",
            now(true),
        ),
        ("UPDATE sessions SET last_heartbeat = NOW()", vec![]),
        (
            "INSERT INTO sessions (session_key, agent_id, status, last_heartbeat)
             VALUES ('two', 'lab-agent', 'awaiting_bg', NOW())",
            now(true),
        ),
        (
            "UPDATE sessions SET status = 'idle' WHERE session_key = 'one'",
            now(true),
        ),
        (
            "UPDATE sessions SET status = 'idle' WHERE session_key = 'two'",
            now(false),
        ),
    ] {
        assert_eq!(heard(&mut listener, change).await, told, "{change}");
    }
    drop(listener);
    site.close().await;
}

#[tokio::test]
async fn one_missing_pull_request_does_not_hide_the_others_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.coord().await;
    let mut children = [child(2), child(3)];
    let pull = |n: i64, state: &str| json!({"url": format!("https://github.com/Owner/Repo/pull/{n}"), "state": state});
    let foreign = json!({"url": "https://github.com/Other/Repo/pull/99", "state": "OPEN"});
    let mentions = [pull(20, "MERGED"), pull(21, "CLOSED"), foreign, json!({})];
    let mentions = mentions.map(|by| json!({"source": by}));
    children[0]["mentions"]["nodes"] = json!(mentions);
    site.synced(&children).await;
    let seen =
        json!({"number": 20, "url": "https://github.com/owner/repo/pull/20", "state": "merged"});
    assert_eq!(site.item("issue-2").await["pull_request"], seen);
    site.sql(
        "UPDATE project_items SET pr_from_stage = true, pr_state = 'open',
             pr_url = 'https://github.com/owner/repo/pull/' || issue_number * 100,
             pr_number = issue_number * 100",
    )
    .await;
    let answer = |query: &str, field: &dyn Fn(&str) -> String| {
        if query.contains("subIssues") {
            return page(&children, "");
        }
        let urls = ["u0", "u1"].map(field);
        let found = urls.map(|url| match url.ends_with("/300") {
            true => pull(300, "MERGED"),
            false => Value::Null,
        });
        json!({"u0": found[0], "u1": found[1]})
    };
    site.hub(&answer).await;
    assert_eq!(
        site.item("issue-3").await["pull_request"]["state"],
        "merged"
    );
    assert_eq!(site.item("issue-2").await["pull_request"], Value::Null);
    site.hub(&answer).await;
    assert_eq!(
        site.item("issue-3").await["pull_request"]["state"],
        "merged"
    );
    let item = site.item("issue-3").await;
    let patch = json!({"expected_revision":item["revision"],"issue_number":33});
    site.done("PATCH", "/projects/code/items/issue-3", patch)
        .await;
    let changed = site.item("issue-3").await;
    assert_eq!(changed["issue"]["number"], 33);
    assert_eq!(changed["issue"]["title"], Value::Null);
    assert_eq!(changed["issue"]["assignees"], json!([]));
    assert_eq!(changed["labels"], json!([]));
    assert_eq!(changed["pull_request"], Value::Null);
    site.close().await;
}

#[tokio::test]
async fn rejected_observation_rolls_back_the_whole_project_sync_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.sql("ALTER TABLE project_items ADD CONSTRAINT reject_observe CHECK (issue_title IS NULL)")
        .await;
    site.synced(&[child(2)]).await;
    assert!(site.pages("limit=50").await.is_empty());
    assert_eq!(
        site.get("/projects/code/items").await["sources"]["github"]["error"]["reason"],
        "github_sync_failed"
    );
    site.close().await;
}

#[tokio::test]
async fn periodic_sync_leaves_disabled_repositories_alone_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.sql("UPDATE github_repos SET sync_enabled = false")
        .await;
    site.synced(&[child(2)]).await;
    assert!(site.pages("limit=50").await.is_empty());
    let mine = json!({"id": "mine", "title": "손으로", "repo": "Owner/Repo", "issue_number": 4});
    site.done("POST", "/projects/code/items", mine).await;
    site.sql("UPDATE projects SET repo = NULL, umbrella_issue = NULL")
        .await;
    site.sql(
        "UPDATE project_items SET pending_parent = '{\"issue\": 4, \"from\": 1}', pr_number = 20,
             pr_url = 'https://github.com/owner/repo/pull/20', pr_state = 'open'",
    )
    .await;
    site.hub(|_, _| panic!("a disabled repository was read"))
        .await;
    site.close().await;
}

#[tokio::test]
async fn late_pull_request_response_cannot_reopen_a_merge_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.synced(&[child(3)]).await;
    site.sql("UPDATE project_items SET pr_from_stage = true, pr_url = 'https://github.com/owner/repo/pull/30', pr_number = 30, pr_state = 'open'").await;
    let answer = |state: &'static str| {
        move |query: &str, field: &dyn Fn(&str) -> String| {
            if query.contains("subIssues") {
                page(&[child(3)], "")
            } else {
                json!({"u0":{"url":field("u0"),"state":state}})
            }
        }
    };
    let hub = Hub(answer("OPEN"), Some(Delay::default()));
    let delay = hub.1.as_ref().unwrap();
    let first = sync_projects_with_adapter(&site.pool, &site.config.workspaces, None, &hub);
    let second = async {
        delay.started.notified().await;
        site.hub(answer("MERGED")).await;
        delay.release.notify_one();
    };
    await_within(async { tokio::join!(first, second) }, WAIT_CAP).await;
    assert_eq!(
        site.item("issue-3").await["pull_request"]["state"],
        "merged"
    );
    site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn project_controls_track_only_related_live_sessions_through_both_stops_pg() {
    use super::world::{SOON, World, thread};
    for mode in ["finish", "immediate"] {
        let mut world = World::open().await;
        world.project("code", thread()).await;
        world.add("code", "past", "초안").await;
        let server = world.serve(SOON);
        let past = world.turn().await;
        world.write(&past).await;
        world.status("code", "past", "done").await;
        world.add("code", "a", "초안").await;
        let turn = world.turn().await;
        world
            .until(&turn.run(), "run", |r| r["state"] == "started")
            .await;
        drop(server);
        for (key, agent, status) in [
            ("work", "lab-agent", "idle"),
            ("management", "loose", "idle"),
            ("past", "lab-agent", "disconnected"),
        ] {
            sqlx::query("INSERT INTO sessions (session_key, agent_id, status, thread_channel_id) VALUES ($1,$2,$3,$4)")
                .bind(key).bind(agent).bind(status).bind(turn.channel.to_string()).execute(&world.site.pool).await.unwrap();
        }
        let site = &world.site;
        let read = site.get("/projects/code").await;
        let facts = &read["project"]["controls"];
        assert_eq!(facts["sessions"], 1);
        assert_eq!(facts["graph_denied"], "project_session_live");
        assert!(facts["edit_denied"].is_null());
        let items = "/projects/code/items";
        let draft = site
            .done("POST", items, json!({"id":"c","title":"새 일감"}))
            .await;
        assert_eq!(draft["item"]["status"], "draft");
        let patch =
            json!({"expected_revision":site.item("a").await["revision"],"title":"바꾼 제목"});
        site.done("PATCH", "/projects/code/items/a", patch).await;
        let edge = async |id: &str, before: &str| {
            let body =
                json!({"expected_revision":site.item(id).await["revision"],"depends_on":[before]});
            site.send("PATCH", &format!("{items}/{id}"), body).await
        };
        edge("past", "a").await.refused(409, "project_session_live");
        edge("a", "past").await.refused(409, "project_session_live");
        let saved = edge("c", "a").await;
        assert_eq!(saved.status.as_u16(), 200, "{}", saved.json());
        assert_eq!(saved.json()["item"]["depends_on"], json!(["a"]));
        site.done(
            "POST",
            items,
            json!({"id":"d","title":"후속","depends_on":["c"]}),
        )
        .await;
        edge("c", "d").await.refused(422, "dependency_cycle");
        assert_eq!(site.item("c").await["depends_on"], json!(["a"]));
        let stop = json!({"mode":mode,"reason":"중단","expected_control_epoch":read["project"]["control_epoch"]});
        let reply = site.done("POST", "/projects/code/stop", stop.clone()).await;
        assert_eq!(reply["project"]["control"], "stopping");
        assert_eq!(reply["project"]["controls"]["can_resume"], false);
        edge("c", "past").await.refused(409, "project_stopping");
        site.send(
            "POST",
            "/projects/code/items/past/repin",
            json!({"reason":"새 본문 반영"}),
        )
        .await
        .refused(409, "project_stopping");
        site.send("POST", "/projects/code/resume", json!({"reason":"계속"}))
            .await
            .refused(409, "not_stopped");
        if mode == "finish" {
            world.write(&turn).await;
        }
        let server = world.serve(SOON);
        let settled = world
            .until("/projects/code", "project", |p| p["control"] == "stopped")
            .await;
        assert_eq!(settled["controls"]["sessions"], 0);
        assert_eq!(settled["controls"]["can_resume"], true);
        assert!(edge("c", "past").await.status.is_success());
        site.done("POST", "/projects/code/resume", json!({"reason":"계속"}))
            .await;
        site.send("POST", "/projects/code/stop", stop)
            .await
            .refused(409, "control_epoch_conflict");
        world.close(server).await;
    }
}

#[tokio::test]
async fn planned_graph_explains_invalid_edges_and_only_the_next_ready_successors_pg() {
    let site = Site::open().await;
    let project = json!({"id":"code","workspace_id":"lab","name":"작성"});
    site.done(
        "POST",
        "/projects",
        json!({"project":project,"pipeline":pipeline("checked")}),
    )
    .await;
    site.add("a").await;
    site.add("b").await;
    site.add("c").await;
    site.add("d").await;
    let edges = async |id: &str, deps: Value| {
        let path = format!("/projects/code/items/{id}");
        let body = json!({"expected_revision":site.item(id).await["revision"],"depends_on":deps});
        site.send("PATCH", &path, body).await
    };
    assert!(edges("b", json!(["a"])).await.status.is_success());
    assert!(edges("d", json!(["c", "a"])).await.status.is_success());
    let cycle = edges("a", json!(["b"]))
        .await
        .refused(422, "dependency_cycle");
    let path = cycle["context"]["path"].as_array().unwrap();
    assert!(path.contains(&json!("a")) && path.contains(&json!("b")));
    edges("b", json!(["a", "a"]))
        .await
        .refused(422, "dependency_repeated");
    edges("b", json!(["absent"]))
        .await
        .refused(422, "dependency_not_found");
    let read = site.get("/projects/code").await;
    let tasks = &read["project"]["controls"]["tasks"];
    assert_eq!(tasks[1]["ready_after"], "a");
    assert_eq!(tasks[3]["depends_on"], json!(["a", "c"]));
    assert!(tasks[3]["ready_after"].is_null());
    assert_eq!(tasks[2]["status"], "ready");
    assert_eq!(tasks[1]["pending"]["text"], "앞선 일감을 기다려요");
    assert_eq!(tasks[1]["phases"][0]["kind"], "needs");
    assert_eq!(tasks[2]["pending"]["text"], "프로젝트를 켜면 시작해요");
    let hold = json!({"expected_item_revision":tasks[1]["revision"], "waiting":{
        "reason":"blocked","text":"대기","condition":{"kind":"after","at":"2099-01-01T00:00:00Z"}}});
    site.done("PUT", "/projects/code/items/b/waiting", hold)
        .await;
    let start = json!({"expected_revision":read["project"]["revision"], "status":"active"});
    let active = site.done("PATCH", "/projects/code", start).await;
    assert_eq!(active["project"]["status"], "active");
    assert!(active["project"]["controls"]["tasks"][1]["ready_after"].is_null());
    let stop = json!({"mode":"finish","reason":"기록만 늘어남","expected_control_epoch":read["project"]["control_epoch"]});
    site.done("POST", "/projects/code/stop", stop).await;
    site.close().await;
}

#[tokio::test]
async fn a_misspelled_stop_precondition_cannot_stop_a_project_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    let stop = json!({"mode":"immediate","reason":"점검","expected_epoch":3});
    site.send("POST", "/projects/code/stop", stop)
        .await
        .refused(400, "invalid_body");
    assert_eq!(
        site.get("/projects/code").await["project"]["control"],
        "running"
    );
    site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_revived_session_defers_one_issue_until_stopped_again_pg() {
    use super::world::{SOON, World, thread};
    use crate::db::dispatched_sessions::{HookSessionUpsert, upsert_hook_session_pg};

    let mut world = World::open().await;
    world.project("code", thread()).await;
    let server = world.serve(SOON);
    world.sync("OPEN", "", "").await;
    let turn = world.turn().await;
    world
        .until(&turn.run(), "run", |r| r["state"] == "started")
        .await;
    let site = &world.site;
    let path = "/projects/code/stop";
    site.done("POST", path, json!({"mode":"finish","reason":"점검"}))
        .await;
    world.write(&turn).await;
    world
        .until("/projects/code", "project", |p| p["control"] == "stopped")
        .await;

    upsert_hook_session_pg(
        &site.pool,
        HookSessionUpsert {
            session_key: "again",
            agent_id: Some("lab-agent"),
            provider: &turn.provider,
            status: "idle",
            thread_channel_id: Some(&turn.channel.to_string()),
            channel_id: Some(&turn.parent.to_string()),
            instance_id: None,
            session_info: None,
            model: None,
            tokens: None,
            cwd: None,
            claude_session_id: None,
            raw_provider_session_id: None,
            turn_start_nonce: None,
            dispatched_origin: false,
        },
    )
    .await
    .unwrap();
    let children = [child(7), child(8)];
    site.synced(&children).await;
    let read = site.get("/projects/code").await;
    let project = &read["project"];
    assert_eq!(project["sources"]["github"]["status"], "ok", "{project}");
    assert_eq!(site.item("issue-7").await["title"], "초안");
    assert_eq!(site.item("issue-8").await["title"], "일 8");
    assert_eq!(project["controls"]["stop_modes"], json!(["immediate"]));
    site.send("POST", "/projects/code/resume", json!({"reason":"계속"}))
        .await
        .refused(409, "project_session_live");
    let stop = json!({"mode":"immediate","reason":"세션 종료","expected_control_epoch":project["control_epoch"]});
    site.done("POST", path, stop).await;
    let stopped = world
        .until("/projects/code", "project", |p| {
            p["controls"]["can_resume"] == true
        })
        .await;
    assert_eq!(stopped["controls"]["stop_modes"], json!([]));
    site.synced(&children).await;
    assert_eq!(site.item("issue-7").await["title"], "일 7");
    world.close(server).await;
}

#[cfg(unix)]
#[tokio::test]
async fn unknown_and_external_runs_keep_both_stop_modes_locked_pg() {
    use super::world::{SOON, World, headless, pending};
    for mode in ["finish", "immediate"] {
        for field in ["unknown", "external"] {
            let mut world = World::open().await;
            world.project("code", headless()).await;
            world.add("code", "fix", "초안").await;
            if field == "unknown" {
                world.flag("land-fix.hold");
                world.node = "there";
                let lost = world.serve(SOON);
                world.called("land-fix", 1).await;
                drop(lost);
                world.node = "here";
                let gone = "INSERT INTO worker_nodes (instance_id, last_heartbeat_at)
                            VALUES ('there', NOW() - INTERVAL '1 hour')";
                sqlx::query(gone).execute(&world.site.pool).await.unwrap();
            } else {
                let mut answer = pending(json!({"deployment":73}));
                answer["check_after_s"] = json!(3600);
                world.answers("land-fix", &answer);
            }
            let server = world.serve(SOON);
            world
                .until("/project-runs", "runs", |rs| {
                    rs.as_array().unwrap().iter().any(|r| {
                        if field == "unknown" {
                            r["state"] == "unknown"
                        } else {
                            r["handle"]["deployment"] == 73 && !r["check_after"].is_null()
                        }
                    })
                })
                .await;
            drop(server);
            let site = &world.site;
            let items = "/projects/code/items";
            let next = site
                .done("POST", items, json!({"id":"next","title":"새 일감"}))
                .await;
            let edge = json!({"expected_revision":next["item"]["revision"],"depends_on":["fix"]});
            site.done("PATCH", "/projects/code/items/next", edge).await;
            assert_eq!(site.item("next").await["depends_on"], json!(["fix"]));
            site.done(
                "POST",
                items,
                json!({"id":"later","title":"후속","depends_on":["next"]}),
            )
            .await;
            assert_eq!(site.item("later").await["depends_on"], json!(["next"]));
            let stopped = site
                .done(
                    "POST",
                    "/projects/code/stop",
                    json!({"mode":mode,"reason":"정지"}),
                )
                .await;
            let facts = &stopped["project"]["controls"];
            assert_eq!(facts[field], 1);
            assert_eq!(facts["edit_denied"], "project_stopping");
            assert_eq!(facts["can_resume"], false);
            site.send(
                "POST",
                "/projects/code/items",
                json!({"id":"b","title":"대기"}),
            )
            .await
            .refused(409, "project_stopping");
            site.send(
                "POST",
                "/projects/code/items/fix/actions",
                json!({"action":"reopen","reason":"준비"}),
            )
            .await
            .refused(409, "project_stopping");
            site.send("POST", "/projects/code/resume", json!({"reason":"계속"}))
                .await
                .refused(409, "not_stopped");
            let server = world.serve(SOON);
            world.close(server).await;
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn preparing_retry_keeps_the_failure_limit_until_resume_and_one_grant_pg() {
    use super::world::{SOON, World, headless};
    let world = World::open().await;
    world
        .shaped("code", headless(), |body| {
            let stages = &mut body["pipeline"]["stages"];
            stages[0]["limit"] = json!(1);
            stages[0]["on_limit"] = json!(["retry", "accept", "stop"]);
            stages[1]["run"]["with"] = json!({});
            stages[3]["run"]["with"] = json!({"word":"초안"});
        })
        .await;
    let server = world.serve(SOON);
    world.add("code", "a", "제목").await;
    let question = world.question("code", "a").await;
    world.decide(&question, Some("stop")).await;
    let failed = world.status("code", "a", "failed").await;
    let site = &world.site;
    let action = |p: &Value| {
        json!({"action":"reopen","reason":"재시도","expected":{
        "control_epoch":p["control_epoch"],"pipeline_revision":p["pipeline_revision"],"revision":failed["revision"]}})
    };
    let path = "/projects/code/items/a/actions";
    let live = site.get("/projects/code").await;
    site.send("POST", path, action(&live["project"]))
        .await
        .refused(409, "not_stopped");
    let stopped = site
        .done(
            "POST",
            "/projects/code/stop",
            json!({"mode":"immediate","reason":"확인"}),
        )
        .await;
    assert_eq!(
        stopped["project"]["controls"]["tasks"][0]["retryable"],
        true
    );
    let attempts = world.runs(&failed).await.len();
    site.done("POST", path, action(&stopped["project"])).await;
    assert_eq!(world.runs(&failed).await.len(), attempts);
    assert_eq!(
        site.get("/projects/code").await["project"]["controls"]["tasks"][0]["retryable"],
        false
    );
    site.done("POST", "/projects/code/resume", json!({"reason":"계속"}))
        .await;
    let again = world.question("code", "a").await;
    assert_ne!(again["id"], question["id"]);
    world.called("write-a", 1).await;
    world.decide(&again, Some("retry")).await;
    world.status("code", "a", "done").await;
    world.called("write-a", 2).await;
    world.close(server).await;
}

#[tokio::test]
async fn review_screenshot_in_one_issue_keeps_sibling_sync_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    let body =
        "요약\n\n## 왜 하나요\n이유\n\n## 무엇이 달라지나요\n- 변화\n\n## 완료 기준\n- [ ] 된다";
    let mut first = child(7);
    let mut second = child(8);
    first["body"] = json!(body);
    second["body"] = json!("## DoD\n- [ ] 첫 기준");
    site.synced(&[first.clone(), second.clone()]).await;
    assert_eq!(
        site.item("issue-8").await["acceptance"][0]["text"],
        "첫 기준"
    );
    first["body"] = json!(body.replace("이유", "이유\n<img width=\"600\" alt=\"image\" src=\"https://github.com/user-attachments/assets/x\" />"));
    second["body"] = json!("## DoD\n- [ ] 바뀐 기준");
    site.synced(&[first.clone(), second]).await;
    assert_eq!(
        site.item("issue-8").await["acceptance"][0]["text"],
        "바뀐 기준"
    );
    assert_eq!(site.item("issue-7").await["body"], first["body"]);
    assert_eq!(
        site.get("/projects/code/items").await["sources"]["github"]["status"],
        "ok"
    );
    site.close().await;
}

#[tokio::test]
async fn timeline_uses_overlapping_runs_and_their_own_revision_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
    site.coord().await;
    site.add("fix").await;
    site.finish("fix", "make", json!({"status":"ok","outputs":{"doc":1}}))
        .await;
    site.add("sample").await;
    site.sql("UPDATE project_items SET eval = '{}' WHERE id = 'sample'")
        .await;
    site.sql(
        "UPDATE stage_runs SET reserved_at = '2026-12-24 22:00Z',
         started_at = '2026-12-25 02:00Z', settled_at = '2026-12-25 02:00Z'",
    )
    .await;
    let range = "from=2026-12-25T00:00:00Z&to=2026-12-25T01:00:00Z";
    let path = format!("/project-timeline?project=code&{range}");
    let data = site.get(&path).await;
    let workspace = format!("/project-timeline?workspace=lab&{range}");
    assert_eq!(data, site.get(&workspace).await);
    assert_eq!(seqs(&data["items"]), ["fix"]);
    let run = &data["items"][0]["runs"][0];
    assert_eq!(run["name"], "만들기");
    assert_eq!(run["start"], "2026-12-24T22:00:00Z");
    assert_eq!(run["end"], "2026-12-25T02:00:00Z");
    assert!(run.get("input").is_none());
    let later = "/project-timeline?project=code&from=2026-12-25T02:00:00Z&to=2026-12-25T03:00:00Z";
    assert_eq!(site.get(later).await["items"][0]["runs"], json!([]));
    site.close().await;
}

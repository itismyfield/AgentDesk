use std::collections::BTreeSet;

use futures::future::BoxFuture;
use sqlx::postgres::PgListener;

use super::*;
use crate::config::TestEnvVarGuard;
use crate::config::test_env_lock::acquire_shared_test_env_lock;
use crate::config_live_reload::{install, test_live_guard_after_shared_test_env_lock};
use crate::domain::pipeline::ItemInput;
use crate::github::GitHubAdapter;
use crate::github::sync::sync_projects_with_adapter;
use crate::server::routes::docs::all_endpoints;
use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

#[derive(Default)]
struct Delay {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

struct Hub<F>(F, Option<Delay>);

impl<F: Fn(&str, &dyn Fn(&str) -> String) -> Value + Send + Sync> GitHubAdapter for Hub<F> {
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

pub(super) fn child(number: i64) -> Value {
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
    pub(super) async fn store_question(&self, run: &Value) -> uuid::Uuid {
        use crate::db::decisions::requests::{NewRequest, create_on_tx};
        let id = run["id"].as_str().unwrap();
        let ask = &run["input"]["ask"];
        let options: Vec<_> = serde_json::from_value(ask["options"].clone()).unwrap();
        let mut tx = self.pool.begin().await.unwrap();
        let new = NewRequest {
            agent_id: "lab-agent",
            logical_channel_id: 1,
            target_channel_id: 1,
            request_ref: id,
            idempotency_key: id,
            payload_sha256: "p",
            capability_sha256: "c",
            title: ask["question"].as_str().unwrap(),
            options: &options,
            stage_run_id: Some(id.parse().unwrap()),
            record_only: true,
            ..NewRequest::default()
        };
        let request = create_on_tx(&mut tx, &new).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        request
    }

    pub(super) async fn publish_question(&self, id: uuid::Uuid) {
        use crate::db::decisions::requests::{
            PublicationOutcome, begin_publication, settle_publication,
        };
        let posted = PublicationOutcome::Disabled {
            thread_id: id.as_u64_pair().1,
            message_id: 7,
        };
        assert!(
            begin_publication(&self.pool, id, 3, 4, 5, &[])
                .await
                .unwrap()
        );
        assert!(settle_publication(&self.pool, id, posted).await.unwrap());
    }

    pub(super) async fn pick(&self, id: uuid::Uuid, ordinal: i16) {
        use crate::db::decisions::{
            discussion::{Admission, Source, admit},
            requests,
        };
        let row = requests::load(&self.pool, id).await.unwrap().unwrap();
        let source = Source::Dashboard {
            idempotency_key: None,
        };
        let recorded = admit(&self.pool, &row, (1, source), Some(&[ordinal]), "")
            .await
            .unwrap();
        assert!(matches!(recorded, Admission::Recorded(_)));
    }

    pub(super) async fn project(&self, id: &str, name: &str) {
        let project = json!({"id": id, "workspace_id": "lab", "name": id, "status": "active"});
        let body = json!({"project": project, "pipeline": pipeline(name)});
        self.done("POST", "/projects", body).await;
    }

    pub(super) async fn sql(&self, change: &'static str) -> u64 {
        let changed = sqlx::query(change).execute(&self.pool).await.unwrap();
        changed.rows_affected()
    }

    async fn umbrella(&self) {
        self.project("code", "checked").await;
        self.sql("UPDATE projects SET repo = 'owner/repo', umbrella_issue = 1")
            .await;
    }

    pub(super) async fn synced(&self, children: &[Value]) {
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

    pub(super) async fn item(&self, id: &str) -> Value {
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

    pub(super) async fn finish(&self, id: &str, stage: &str, report: Value) {
        let run = self
            .start(&format!("/projects/code/items/{id}"), stage)
            .await;
        let Some(run) = run else {
            panic!("{id} {stage}: {}", self.item(id).await);
        };
        self.settle(&run["id"], report).await;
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
async fn synced_issue_reserves_only_unchecked_completion_criteria_pg() {
    let site = Site::open().await;
    site.umbrella().await;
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
    let rejected = site.start("/projects/code/items/issue-8", "make").await;
    assert_eq!(rejected, None);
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
    site.synced(&[child(7)]).await;
    let path = "/projects/code/items/issue-7/waiting";
    let hold = async |waiting: Value| {
        let revision = site.item("issue-7").await["revision"].take();
        let body = json!({"expected_item_revision": revision, "waiting": waiting});
        site.send("PUT", path, body).await
    };
    let start = async || site.start("/projects/code/items/issue-7", "make").await;
    for waiting in [
        json!({"reason":"blocked","text":"소유자 기기 연결","condition":{"kind":"owner_device"}}),
        json!({"reason":"blocked","text":"소유자 버튼 대기","condition":{"kind":"after","automatic":"retry","at":"2099-01-01T00:00:00Z"}}),
        json!({"reason":"blocked","text":"내일 사람 답변","condition":{"kind":"after","at":"2099-01-01T00:00:00Z"}}),
        json!({"reason":"blocked","text":"사용자 승인 대기","condition":{"kind":"after","automatic":"scheduled","at":"2099-01-01T00:00:00Z"}}),
    ] {
        hold(waiting)
            .await
            .refused(422, "waiting_decision_required");
        assert!(site.item("issue-7").await["waiting"].is_null());
    }
    assert_eq!(site.get("/project-runs").await["runs"], json!([]));
    let unconditional = json!({"reason": "blocked", "text": "열쇠가 없다"});
    hold(unconditional.clone())
        .await
        .refused(422, "waiting_condition_required");
    let item = site.item("issue-7").await;
    assert_eq!(
        (&item["status"], &item["waiting"]),
        (&json!("needs_decision"), &Value::Null)
    );
    assert_eq!(start().await, None);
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
    assert!(start().await.is_some());
    site.close().await;
}

#[tokio::test]
async fn pending_report_cannot_create_a_person_wait_without_a_decision_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.synced(&[child(7)]).await;
    let run = site
        .start("/projects/code/items/issue-7", "make")
        .await
        .unwrap();
    let path = format!("/project-runs/{}/result", run["id"].as_str().unwrap());
    for report in [
        json!({"status":"pending","check_after_s":600,"reason":"사용자 승인 대기"}),
        json!({"status":"pending","reason":"awaiting user reply"}),
        json!({"status":"pending","check_after_s":600,"reason":"소유자의 단추를 기다립니다"}),
        json!({"status":"pending","reason":"소유자 기기 연결 대기"}),
        json!({"status":"pending","question":"기기를 연결해 주세요."}),
    ] {
        site.send("POST", &path, json!({"token":"held","report":report}))
            .await
            .refused(422, "waiting_decision_required");
        assert!(site.item("issue-7").await["waiting"].is_null());
    }
    site.settle(
        &run["id"],
        json!({"status":"pending","check_after_s":600,"reason":"PR CI 대기 중, 사용자 확인은 필요 없음"}),
    ).await;
    site.settle(
        &run["id"],
        json!({"status":"pending","check_after_s":600,"reason":"한도 풀림"}),
    )
    .await;
    site.settle(
        &run["id"],
        json!({"status":"needs_decision","question":"기기를 연결할까요?",
        "options":[{"key":"go","label":"연결 뒤 진행"},{"key":"stop","label":"중단","ends_item":true}]}),
    )
    .await;
    let item = site.item("issue-7").await;
    assert_eq!(item["status"], "needs_decision");
    let all = site.get("/project-runs").await["runs"]
        .as_array()
        .unwrap()
        .to_vec();
    let ask = all
        .iter()
        .filter(|r| r["state"] != "settled" && r["executor"]["type"] == "decision")
        .collect::<Vec<_>>();
    assert_eq!(ask.len(), 1);
    assert_eq!(ask[0]["input"]["ask"]["question"], "기기를 연결할까요?");
    site.close().await;
}

#[tokio::test]
async fn a_hold_without_a_condition_leaves_the_active_hold_in_place_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.synced(&[child(7)]).await;
    let hold = async |waiting: Value| {
        let revision = site.item("issue-7").await["revision"].take();
        let body = json!({"expected_item_revision": revision, "waiting": waiting});
        site.send("PUT", "/projects/code/items/issue-7/waiting", body)
            .await
    };
    site.add("publish").await;
    let condition = json!({"kind":"item_released","uid":site.item("publish").await["uid"],"required_result":"배포 주소"});
    let active = json!({"reason": "blocked", "text": "배포 대기", "condition": condition});
    assert!(hold(active).await.status.is_success());
    let before = site.item("issue-7").await;
    hold(json!({"reason": "blocked", "text": "메모"}))
        .await
        .refused(409, "stage_not_ready");
    let after = site.item("issue-7").await;
    assert_eq!(after["waiting"]["condition"]["kind"], "item_released");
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
    let path = "/projects/code/items/fix";
    assert_eq!(site.start(path, "ship").await, None);
    site.finish("fix", "make", json!({"status":"pending"}))
        .await;
    let item = site.item("fix").await;
    change_level(&site, "small").await;
    let design = json!({"status":"ok","outputs":{"doc":1}});
    site.finish("fix", "make", design).await;
    let next = site.item("fix").await;
    assert_eq!(seqs(&next["stages"]), ["make", "ship"]);
    assert_eq!(next["board_stage"], "ship");
    let run = site.start(path, "ship").await.unwrap();
    assert_eq!(
        run["input"]["refs"][0]["run_id"],
        item["stages"][0]["run_id"]
    );
    site.close().await;
}

#[tokio::test]
async fn a_claimed_design_keeps_its_result_after_a_level_change_pg() {
    use crate::db::projects::runs;

    let site = design_pipeline("top").await;
    let run = site
        .start("/projects/code/items/fix", "make")
        .await
        .unwrap();
    change_level(&site, "small").await;
    let uid = site.item("fix").await["uid"].as_str().unwrap().parse();
    let (uid, workspaces) = (uid.unwrap(), &site.config.workspaces);
    runs::plan(&site.pool, workspaces, uid, runs::NO_SEAT, "server")
        .await
        .unwrap();
    let report = json!({"status":"ok","outputs":{"doc":1}});
    let sent = site.settle(&run["id"], report).await;
    assert_eq!(sent["accepted"], true);
    assert_eq!(sent["run"]["outcome"], "passed");
    site.close().await;
}

#[tokio::test]
async fn a_claimed_implementation_keeps_a_later_design_out_pg() {
    let site = design_pipeline("small").await;
    let path = "/projects/code/items/fix";
    assert!(site.start(path, "ship").await.is_some());
    change_level(&site, "top").await;
    assert_eq!(site.start(path, "make").await, None);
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
    let path = "/projects/code/items/fix";
    assert_eq!(site.start(path, "ship").await, None);
    assert_eq!(site.item("fix").await["status"], "needs_decision");
    let runs = site.get("/project-runs").await["runs"].take();
    let id = runs[0]["id"].as_str().unwrap().parse().unwrap();
    let workspaces = &site.config.workspaces;
    crate::db::projects::runs::choose(&site.pool, workspaces, id, "go", None, "시험")
        .await
        .unwrap();
    assert!(site.start(path, "ship").await.is_some());
    site.close().await;
}

#[tokio::test]
async fn a_reason_recorded_before_conditions_existed_does_not_stop_work_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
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
    let one = "/projects/code/items/one";
    let same = "/projects/code/items/same";
    let (a, b) = tokio::join!(site.start(one, "make"), site.start(same, "make"));
    let (first, refused, waiting) = if a.is_some() {
        (a, b, same)
    } else {
        (b, a, one)
    };
    assert_eq!(refused, None);
    let different = "/projects/code/items/different";
    assert!(site.start(different, "make").await.is_some());
    let report = json!({"status":"ok","outputs":{"doc":1}});
    site.settle(&first.unwrap()["id"], report).await;
    assert!(site.start(waiting, "make").await.is_some());
    site.close().await;
}

#[tokio::test]
async fn issue_file_lists_scope_reservations_until_work_starts_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    let listed = |number: i64, files: &str| {
        let mut issue = child(number);
        issue["body"] = json!(format!("{files}\n\n## DoD\n- [ ] 된다"));
        issue
    };
    let path = |number: i64| format!("/projects/code/items/issue-{number}");
    let files = async |number: i64| {
        let mut item = site.item(&format!("issue-{number}")).await;
        item["input"]["target_files"].take()
    };
    site.sql("UPDATE projects SET max_active_items = 99").await;
    let mut issues = vec![
        listed(
            11,
            "## 대상 파일\n- `src/c.rs`\n- ../밖.rs\n- 화면을 고친다",
        ),
        listed(12, "## 대상 파일\n- src/C.rs"),
        listed(13, "## 대상 파일\n- src/d.rs"),
        listed(14, "## 대상 파일\n- src/c.rs"),
        listed(15, "src/c.rs를 고친다"),
        listed(16, "## 대상 파일\n- /etc/hosts"),
        listed(17, "## 대상 파일\n- src/e.rs"),
    ];
    site.synced(&issues).await;
    for (number, expected) in [
        (11, json!(["src/c.rs"])),
        (12, json!(["src/C.rs"])),
        (13, json!(["src/d.rs"])),
        (15, Value::Null),
        (16, Value::Null),
    ] {
        assert_eq!(files(number).await, expected, "issue-{number}");
    }
    let written = json!({
        "expected_revision": site.item("issue-14").await["revision"],
        "input": {"target_files": ["src/f.rs"]}
    });
    site.done("PATCH", &path(14), written).await;
    issues[3] = listed(14, "## 대상 파일\n- src/f.rs");
    site.synced(&issues).await;
    assert!(site.start(&path(15), "make").await.is_some());
    let first = site.start(&path(11), "make").await.unwrap();
    assert_eq!(site.start(&path(12), "make").await, None);
    let waiting = site.item("issue-12").await["status_reason"]["waiting"].take();
    assert_eq!(waiting[0]["reason"], "file_conflict", "{waiting}");
    assert!(site.start(&path(13), "make").await.is_some());
    assert!(site.start(&path(16), "make").await.is_some());

    issues[0] = listed(11, "## 대상 파일\n- src/g.rs");
    issues[2] = listed(13, "목록을 지웠다");
    issues[3] = listed(14, "## 대상 파일\n- src/h.rs");
    issues[6] = listed(17, "목록을 지웠다");
    site.synced(&issues).await;
    for (number, expected) in [
        (11, json!(["src/c.rs"])),
        (13, json!(["src/d.rs"])),
        (14, json!(["src/f.rs"])),
        (17, Value::Null),
    ] {
        assert_eq!(files(number).await, expected, "issue-{number}");
    }
    assert!(site.start(&path(14), "make").await.is_some());
    assert_eq!(site.start(&path(12), "make").await, None);
    issues[1] = listed(12, "## 대상 파일\n- src/i.rs");
    site.synced(&issues).await;
    assert_eq!(files(12).await, json!(["src/i.rs"]));
    assert!(site.start(&path(12), "make").await.is_some());
    issues.push(listed(18, "## 대상 파일\n- src/c.rs"));
    site.synced(&issues).await;
    assert_eq!(site.start(&path(18), "make").await, None);
    site.settle(&first["id"], json!({"status":"ok","outputs":{"doc":1}}))
        .await;
    assert!(site.start(&path(18), "make").await.is_some());
    issues.push(listed(19, "## 대상 파일\n- src/j.rs\n- `Makefile` 빌드"));
    issues.push(listed(20, "## 대상 파일\n- src/k.rs\n- `Makefile` 시험"));
    site.synced(&issues).await;
    assert!(site.start(&path(19), "make").await.is_some());
    assert_eq!(site.start(&path(20), "make").await, None);
    issues.push(listed(21, "## 대상 파일\n- src/l.rs\n- `design notes.md`"));
    issues.push(listed(22, "## 대상 파일\n- src/m.rs\n- `design notes.md`"));
    site.synced(&issues).await;
    assert!(site.start(&path(21), "make").await.is_some());
    assert_eq!(site.start(&path(22), "make").await, None);
    site.close().await;
}

#[test]
fn item_guide_lists_every_accepted_field_and_nothing_else() {
    let mut guides = all_endpoints().iter();
    let guide = guides.find(|by| by.method == "POST" && by.path == "/api/projects/{id}/items");
    let params = guide.unwrap().params.iter();
    let listed = params.filter(|(_, param)| param.location.split(", ").any(|at| at == "body"));
    let listed: BTreeSet<_> = listed.map(|(name, _)| name.clone()).collect();
    let accepted = json!(ItemInput::default());
    let accepted: BTreeSet<_> = accepted.as_object().unwrap().keys().cloned().collect();
    assert_eq!(listed, accepted);
}

#[tokio::test]
async fn an_issue_belongs_to_one_project_by_request_and_by_constraint_pg() {
    let lock = acquire_shared_test_env_lock();
    let live = test_live_guard_after_shared_test_env_lock();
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
    make("listed", "owner/listed", 4)
        .await
        .refused(422, "repo_not_registered");
    let mut config = Config::clone(&site.config);
    let github = json!({"repos": ["Owner/Listed"], "repo_dirs": {"Owner/Mapped": "mapped"}});
    config.github = serde_json::from_value(github).unwrap();
    install(config);
    make("odd", "Owner/Other", 2)
        .await
        .refused(422, "repo_not_registered");
    assert_eq!(make("listed", "owner/listed", 4).await.status.as_u16(), 201);
    let change = json!({"expected_revision": 1, "repo": "owner/mapped"});
    site.done("PATCH", "/projects/listed", change).await;
    let known = sqlx::query_scalar("SELECT id FROM github_repos ORDER BY id");
    let known: Vec<String> = known.fetch_all(&site.pool).await.unwrap();
    assert_eq!(known, ["Owner/Listed", "Owner/Mapped", "Owner/Repo"]);
    assert_eq!(make("docs", "Owner/Repo", 3).await.status.as_u16(), 201);
    let closing = |id: &str, issue: i64| {
        json!({
            "id": id, "title": id, "repo": "Owner/Repo", "issue_number": issue,
            "closes_issue": true, "acceptance": [{"id": "done", "text": "된다"}]
        })
    };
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
    drop((gh, live, lock));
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
    site.synced(&[child(2), child(3)]).await;
    let mine = json!({
        "id": "issue-4", "title": "손으로", "repo": "Owner/Repo", "issue_number": 4,
        "closes_issue": true, "acceptance": [{"id": "done", "text": "된다"}]
    });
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
async fn opening_a_stage_thread_tells_the_open_item_to_read_its_link_pg() {
    use crate::db::projects::runs;
    let site = Site::open().await;
    let workspaces = &site.config.workspaces;
    site.project("code", "checked").await;
    site.add("a").await;
    let run = site.start("/projects/code/items/a", "make").await.unwrap();
    let uid = run["item_uid"].as_str().unwrap().parse().unwrap();
    let mut listener = site.listen().await;
    let open = |open: &mut runs::Open| {
        open.case.runs[0].evidence["thread_id"] = json!("42");
        Ok(())
    };
    let opened = runs::change(&site.pool, workspaces, uid, false, "server", open).await;
    opened.unwrap();
    let heard = site.heard(&mut listener).await;
    assert!(heard.iter().any(|event| event["id"] == "a"));
    assert_eq!(site.item("a").await["stages"][0]["thread"], "42");
    drop(listener);
    site.close().await;
}

#[tokio::test]
async fn recorded_hold_requires_a_condition_and_blocks_until_it_releases_pg() {
    let site = Site::open().await;
    site.umbrella().await;
    site.synced(&[child(7)]).await;
    let path = "/projects/code/items/issue-7/waiting";
    let revision = site.item("issue-7").await["revision"].take();
    site.add("publish").await;
    let condition = json!({"kind":"item_released","uid":site.item("publish").await["uid"],"required_result":"배포 주소"});
    let hold = |reason: &str, text: &str, revision: &Value| {
        let waiting = json!({"reason": reason, "text": text, "condition":condition});
        json!({"expected_item_revision": revision, "waiting": waiting})
    };
    let blocked = hold("blocked", " 배포 주소 대기 ", &revision);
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
    let held = json!({"reason": "blocked", "text": "배포 주소 대기", "decision_request_id": null, "condition":condition});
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
    let held = site.start("/projects/code/items/issue-7", "make").await;
    assert_eq!(held, None);
    site.finish(
        "publish",
        "make",
        json!({"status":"ok","outputs":{"doc":1}}),
    )
    .await;
    site.finish(
        "publish",
        "check",
        json!({"status":"ok","measures":{"score":9}}),
    )
    .await;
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
async fn impossible_holds_ask_once_before_any_work_can_begin_pg() {
    use crate::db::projects::runs;

    let site = Site::open().await;
    site.umbrella().await;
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
    let request = site.store_question(&ask["run"]).await;
    let before = site.item("prerequisite").await;
    let released =
        json!({"kind":"item_released","uid":before["uid"],"required_result":"구현 커밋"});
    let decision = json!({"kind":"decision","request_id":request,"option":"go"});
    let hold = async |id: &str, condition: Value| {
        let item = site.item(id).await;
        site.send(
            "PUT",
            &format!("/projects/code/items/{id}/waiting"),
            json!({
                "waiting":{"reason":"blocked","text":"원래 이유 · 사용자 입력 화면 일감이 끝날 때까지","condition":condition},
                "expected_item_revision":item["revision"]
            }),
        )
        .await
    };
    assert!(hold("next", released.clone()).await.status.is_success());
    hold("second", decision.clone())
        .await
        .refused(422, "waiting_decision_required");
    site.publish_question(request).await;
    assert!(hold("second", decision.clone()).await.status.is_success());
    site.done(
        "POST",
        "/projects/code/items",
        json!({
            "id":"delayed","title":"선행 미완료","priority":"1","depends_on":["choice"],"required_results":{"choice":"화면 선택"},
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
    site.pick(request, 2).await;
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
    let held = site.item("delayed").await;
    assert!(!held["waiting"]["condition"].is_null());
    assert_eq!(
        held["status_reason"]["waiting"][0]["reason"],
        "hold_impossible"
    );

    for (id, awaited) in [("next", "prerequisite"), ("second", "고르세요")] {
        let item = site.item(id).await;
        let uid = item["uid"].as_str().unwrap().parse().unwrap();
        let claim = format!("/projects/code/items/{id}");
        if id == "second" {
            assert_eq!(site.start(&claim, "make").await, None);
        }
        for _ in 0..2 {
            let (_, started) = runs::plan(&site.pool, &site.config.workspaces, uid, seat, "server")
                .await
                .unwrap();
            assert!(started.is_empty());
            let shown = site.item(id).await;
            assert_eq!(shown["waiting"].is_null(), id == "second");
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
        assert_eq!(site.start(&claim, "make").await, None);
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
        assert!(site.start(&claim, "make").await.is_some());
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
    assert_eq!(delayed["waiting"]["condition"]["kind"], "item_released");
    let listed = site.get("/project-runs").await["runs"].take();
    let asks = listed.as_array().unwrap().iter();
    let asks = asks.filter(|run| run["item_uid"] == delayed["uid"] && run["kind"] == "ask");
    assert_eq!(asks.count(), 1);
    site.close().await;
}

#[tokio::test]
async fn a_hold_asks_again_when_the_run_ends_without_a_selection_event_pg() {
    use crate::db::projects::runs;
    use uuid::Uuid;

    let site = Site::open().await;
    site.umbrella().await;
    site.add("choice").await;
    site.add("next").await;
    let ask = json!({"stage": "make", "question": "고르세요", "options": [
        {"key": "go", "label": "진행"}, {"key": "other", "label": "다른 방법"}]});
    let ask = site
        .done("POST", "/projects/code/items/choice/ask", ask)
        .await;
    let run: Uuid = ask["run"]["id"].as_str().unwrap().parse().unwrap();
    let request = site.store_question(&ask["run"]).await;
    site.publish_question(request).await;
    let revision = site.item("next").await["revision"].take();
    let condition = json!({"kind": "decision", "request_id": request, "option": "go"});
    let hold = json!({"expected_item_revision": revision, "waiting": {
        "reason": "blocked", "text": "결정을 기다린다", "condition": condition}});
    site.done("PUT", "/projects/code/items/next/waiting", hold)
        .await;
    let start = async || site.start("/projects/code/items/next", "make").await;
    assert_eq!(start().await, None);
    let workspaces = &site.config.workspaces;
    runs::choose(&site.pool, workspaces, run, "go", None, "시험")
        .await
        .unwrap();
    assert!(start().await.is_none());
    let next = site.item("next").await;
    assert_eq!(next["status"], "needs_decision");
    let runs = site.get("/project-runs").await;
    let question = runs["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["item_uid"] == next["uid"])
        .unwrap();
    let request = site.store_question(question).await;
    site.publish_question(request).await;
    site.pick(request, 1).await;
    let id = question["id"].as_str().unwrap().parse().unwrap();
    runs::choose(&site.pool, workspaces, id, "go", None, "시험")
        .await
        .unwrap();
    assert!(start().await.is_some());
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
    site.add("fix").await;
    site.finish("fix", "make", json!({"status":"ok","outputs":{"doc":1}}))
        .await;
    let ready = site.item("fix").await;
    assert_eq!(ready["phases"][0]["kind"], "seat");
    let uid = ready["uid"].as_str().unwrap().parse().unwrap();
    let seat = Seat {
        seat: true,
        ..NO_SEAT
    };
    plan(&site.pool, &site.config.workspaces, uid, seat, "시험")
        .await
        .unwrap();
    site.sql(
        r#"UPDATE stage_runs SET state='started', started_at=now(),
        verdict=CASE stage_id WHEN 'ci' THEN
            '{"report":{"status":"pending","reason":"CI required가 도는 중입니다."}}'::jsonb END
        WHERE stage_id IN ('review','ci')"#,
    )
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
    site.sql(
        r#"UPDATE stage_runs SET state='consumed', started_at=NULL,
        evidence=evidence || jsonb_build_object('error','거절','error_at',now()) WHERE stage_id='review'"#,
    )
    .await;
    let item = site.item("fix").await;
    let mut phases = item["phases"].as_array().unwrap().iter();
    assert!(phases.any(|phase| phase["kind"] == "checking"), "{item}");
    assert!(item["pending"].is_null(), "{item}");
    site.close().await;
}

#[tokio::test]
async fn board_stage_follows_each_engine_transition_pg() {
    let site = Site::open().await;
    site.project("code", "checked").await;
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
    site.start("/projects/code/items/fix", "make")
        .await
        .unwrap();
    let revision = site.item("fix").await["revision"].as_i64().unwrap();
    site.finish("fix", "make", made).await;
    let first = at().await;
    assert_eq!(site.item("fix").await["revision"], revision + 1);
    let stale = json!({"expected_item_revision":revision, "waiting":{"reason":"blocked","text":"이전 칸","condition":{"kind":"after","automatic":"scheduled","at":"2099-01-01T00:00:00Z"}}});
    site.send("PUT", "/projects/code/items/fix/waiting", stale)
        .await
        .refused(409, "item_revision_conflict");
    assert!(first.0 == "check" && first.1 != todo.1);
    let waiting = site.item("fix").await;
    assert_eq!(waiting["phases"][0]["kind"], "seat");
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
    site.sql("UPDATE project_items SET stage_entered_at = NOW() - INTERVAL '2 hours'")
        .await;
    site.sql(
        "UPDATE project_events e SET created_at = i.stage_entered_at - INTERVAL '68 minutes'
              FROM project_items i WHERE e.item_uid = i.uid AND e.kind = 'item_created'",
    )
    .await;
    let status = site.get("/projects/code/status").await;
    assert_eq!(status["items"][0]["elapsed_seconds"], 4080);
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
        {"key": "go", "label": "진행"}, {"key": "stop", "label": "중단","ends_item":true}]});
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
async fn one_missing_pull_request_does_not_hide_the_others_pg() {
    let site = Site::open().await;
    site.umbrella().await;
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
    let mine = json!({
        "id": "mine", "title": "손으로", "repo": "Owner/Repo", "issue_number": 4,
        "acceptance": [{"id": "done", "text": "된다"}]
    });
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
            .done(
                "POST",
                items,
                json!({"id":"c","title":"새 일감","acceptance":[{"id":"done","text":"된다"}]}),
            )
            .await;
        assert_eq!(draft["item"]["status"], "draft");
        let patch =
            json!({"expected_revision":site.item("a").await["revision"],"title":"바꾼 제목"});
        site.done("PATCH", "/projects/code/items/a", patch).await;
        let edge = async |id: &str, before: &str| {
            let body = json!({"expected_revision":site.item(id).await["revision"],"depends_on":[before],"required_results":{(before):"구현 결과"}});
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
            json!({
                "id":"d","title":"후속","depends_on":["c"],
                "required_results":{"c":"구현 결과"},
                "acceptance":[{"id":"done","text":"된다"}]
            }),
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
        let body = json!({"expected_revision":site.item(id).await["revision"],"depends_on":deps,"required_results":{"a":"코드","b":"문서","c":"표","absent":"결과"}});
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
        "reason":"blocked","text":"대기","condition":{"kind":"item_released","uid":site.item("c").await["uid"],"required_result":"표"}}});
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
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
    };
    use crate::db::dispatched_sessions::HookSessionUpsert;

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

    upsert_hook_session_with_identity_pg(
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
        Some(CanonicalSessionIdentity {
            kind: SessionIdentityKind::DiscordChannel,
            discord_token_hash: "discord_0123456789abcdef",
            channel_id: &turn.parent.to_string(),
        }),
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
                .done(
                    "POST",
                    items,
                    json!({
                        "id":"next","title":"새 일감",
                        "acceptance":[{"id":"done","text":"된다"}]
                    }),
                )
                .await;
            let edge = json!({"expected_revision":next["item"]["revision"],"depends_on":["fix"],"required_results":{"fix":"수정본"}});
            site.done("PATCH", "/projects/code/items/next", edge).await;
            assert_eq!(site.item("next").await["depends_on"], json!(["fix"]));
            site.done(
                "POST",
                items,
                json!({
                    "id":"later","title":"후속","depends_on":["next"],
                    "required_results":{"next":"후속 결과"},
                    "acceptance":[{"id":"done","text":"된다"}]
                }),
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
                json!({"id":"b","title":"대기","acceptance":[{"id":"done","text":"된다"}]}),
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

#[cfg(unix)]
fn pull(number: i64) -> Value {
    let url = format!("https://github.com/Owner/Repo/pull/{number}");
    json!({"status": "ok", "outputs": {"pr": {"number": number, "url": url}}})
}

#[cfg(unix)]
async fn landing() -> world::World {
    let world = world::World::with(|source| {
        source["workspaces"]["lab"]["tools"]["merge"] = json!({"argv": ["worker.py"]});
    })
    .await;
    let score = json!([{"measure": "score", "op": ">=", "value": 1}]);
    world.shaped("code", world::headless(), |body| {
        body["pipeline"]["release_after"] = json!("merge");
        body["pipeline"]["stages"] = json!([
            {"id": "make", "name": "구현", "run": {"tool": "write"}, "outputs": {"doc": "data"}},
            {"id": "review", "name": "리뷰", "judges": "make", "pass": score,
             "run": {"tool": "check", "with": {"word": "초안"}}},
            {"id": "land", "name": "착지", "needs": ["make"], "run": {"tool": "land"}, "outputs": {"pr": "data"}},
            {"id": "ci", "name": "CI", "judges": "land", "needs": ["make"], "pass": score,
             "run": {"tool": "check", "with": {"word": "CI"}}, "on_fail": "make"},
            {"id": "merge", "name": "합치기", "needs": ["make", "land"], "run": {"tool": "merge"},
             "outputs": {"main": "data"}},
            {"id": "verify", "name": "실물 확인", "judges": "merge", "needs": ["make"], "pass": score,
             "run": {"tool": "check", "with": {"word": "실물"}}, "on_fail": "make"},
        ]);
    }).await;
    let merged = json!({"status": "ok", "outputs": {"main": 1}});
    world.answers("merge-fix", &merged);
    world.answers("land-fix", &pull(12));
    world.flag("land-fix.hold");
    world
}

#[cfg(unix)]
async fn stop_during(world: &world::World, tool: &str, calls: usize) {
    world.add("code", "fix", "초안").await;
    world.called("land-fix", 1).await;
    world.flag(&format!("{tool}.hold"));
    world.lift("land-fix.hold");
    world.called(tool, calls).await;
    let stop = json!({"mode": "immediate", "reason": "점검"});
    world.site.done("POST", "/projects/code/stop", stop).await;
    let stopped = |project: &Value| project["control"] == "stopped";
    world.until("/projects/code", "project", stopped).await;
    world.lift(&format!("{tool}.hold"));
    world.answers("land-fix", &pull(13));
}

#[cfg(unix)]
async fn sync_merged(site: &Site) {
    let merged = |query: &str, _: &dyn Fn(&str) -> String| match query.contains("subIssues") {
        true => page(&[], ""),
        false => {
            json!({"u0": {"url": "https://github.com/Owner/Repo/pull/12", "state": "MERGED"}})
        }
    };
    site.hub(merged).await;
    let item = site.item("fix").await;
    assert_eq!(item["pull_request"]["state"], "merged");
}

#[cfg(unix)]
const REBUILT: [&str; 6] = [
    "make passed",
    "review passed",
    "land passed",
    "ci passed",
    "merge passed",
    "verify passed",
];

#[cfg(unix)]
#[tokio::test]
async fn an_item_merged_elsewhere_resumes_at_merge_and_is_rebuilt_only_after_verification_fails_pg()
{
    let world = landing().await;
    let server = world.serve(world::SOON);
    stop_during(&world, "write-fix", 2).await;
    for _ in 0..2 {
        sync_merged(&world.site).await;
    }
    world.flag("merge-fix.hold");
    let resume = json!({"reason": "계속"});
    let path = "/projects/code/resume";
    world.site.done("POST", path, resume).await;
    world.called("merge-fix", 1).await;
    assert_eq!(world.calls("write-fix").len(), 2);
    world.lift("merge-fix.hold");
    let steps = world.steps("code", "fix").await;
    let lines = item_lines(&world).await;
    let merged = lines
        .iter()
        .filter(|line| line.contains("1개 머지됐어요 · "));
    assert_eq!(merged.count(), 1, "{lines:?}");
    let begun = [
        "make rejected",
        "review passed",
        "land passed",
        "ci failed",
        "make cancelled",
        "merge passed",
        "verify failed",
    ];
    assert_eq!(steps, [&begun[..], &REBUILT].concat());
    world.close(server).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_redo_asked_for_around_an_outside_merge_is_kept_whenever_the_merge_is_seen_pg() {
    for seen_first in [false, true] {
        let world = landing().await;
        let server = world.serve(world::SOON);
        stop_during(&world, "check-fix", 2).await;
        if seen_first {
            sync_merged(&world.site).await;
        }
        let why = "합친 뒤 CI와 실물까지 다시";
        let redo = json!({"action": "redo", "stage": "make", "reason": why});
        let path = "/projects/code/items/fix/actions";
        world.site.done("POST", path, redo).await;
        if !seen_first {
            sync_merged(&world.site).await;
        }
        let resume = json!({"reason": "계속"});
        let path = "/projects/code/resume";
        world.site.done("POST", path, resume).await;
        let steps = world.steps("code", "fix").await;
        let begun = [
            "make rejected",
            "review passed",
            "land passed",
            "ci cancelled",
        ];
        assert_eq!(steps, [&begun[..], &REBUILT].concat(), "{seen_first}");
        world.close(server).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn goal_draft_uses_registered_private_turn_and_stays_unsaved_pg() {
    use super::world::{World, draft, thread};
    use crate::db::session_transcripts::{
        PersistSessionTranscript, SessionTranscriptEvent, SessionTranscriptEventKind,
        persist_turn_db,
    };
    use crate::db::turns::TerminalOutcome;
    use crate::db::user_sessions::{self, Secret};
    use crate::server::routes::request_actor::{DashboardState, OriginRule};
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;
    use std::sync::atomic::{AtomicU64, Ordering};

    let mut world = World::with(|source| {
        source["agents"] = json!([{"id":"loose","name":"Loose","kind":"secretary"}]);
    })
    .await;
    let next = Arc::new(AtomicU64::new(51000));
    world.discord = MockDiscord::start_with_request(move |method, uri, body| {
        let result = if method == Method::POST && uri.path() == "/api/v10/channels/4242/threads" {
            let request: Value = serde_json::from_slice(body).unwrap();
            assert_eq!(request["type"], 12, "draft must use a private thread");
            let id = next.fetch_add(1, Ordering::SeqCst).to_string();
            Some((
                200,
                json!({
                    "id":id,"type":12,"name":"단계 초안","guild_id":"1234","parent_id":"4242",
                    "thread_metadata":{"archived":false,"locked":false,"auto_archive_duration":1440,
                        "archive_timestamp":"2026-10-02T00:00:00Z"}
                }),
            ))
        } else {
            None
        };
        std::future::ready(result)
    })
    .await;
    let pool = world.site.pool.clone();
    let dashboard = DashboardState::new(Some(pool.clone()), Some(1));
    let router = Router::new()
        .route(
            "/projects/pipeline/draft",
            axum::routing::post(super::super::generate_draft),
        )
        .with_state(super::super::Site {
            pool: Some(pool.clone()),
            config: world.site.config.clone(),
            dashboard,
            node: "here".into(),
            bots: Some(world.bots()),
        })
        .layer(axum::Extension(OriginRule::new(|_| {
            Some("https://example.test".into())
        })));
    let [browser, button, session] = std::array::from_fn(|_| Secret::generate());
    let user_sessions::Opened::Created(pair) =
        user_sessions::open_pairing(&pool, 1, None, None, &browser.hash, "draft")
            .await
            .unwrap()
    else {
        panic!("fixture pairing was not opened");
    };
    let claimed = user_sessions::claim_dm(
        &pool,
        user_sessions::PairingFor::Browser,
        pair.pairing_id,
        1,
        &button.hash,
    );
    assert!(claimed.await.unwrap().is_some());
    user_sessions::press(
        &pool,
        user_sessions::PairingFor::Browser,
        &button.hash,
        1,
        true,
    )
    .await
    .unwrap();
    user_sessions::redeem(
        &pool,
        (pair.pairing_id, &browser.hash),
        1,
        (&session.hash, true),
    )
    .await
    .unwrap();
    let cookie = format!("adk_user_session={}", session.token);
    let request = |body: Value| {
        let req = Request::post("/projects/pipeline/draft")
            .header(header::COOKIE, &cookie)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let app = router.clone();
        tokio::spawn(async move {
            let (parts, body) = app.oneshot(req).await.unwrap().into_parts();
            Reply {
                status: parts.status,
                headers: parts.headers,
                bytes: to_bytes(body, 1 << 20).await.unwrap().to_vec(),
            }
        })
    };
    let respond = async |world: &World, turn: &super::world::Turn, answer: Value| {
        let id = world.finish_turn(turn, TerminalOutcome::Completed).await;
        let channel = turn.channel.to_string();
        let text = answer.to_string();
        let events = [SessionTranscriptEvent {
            content: text.clone(),
            status: Some("success".into()),
            ..SessionTranscriptEvent::new(SessionTranscriptEventKind::Result)
        }];
        assert!(
            persist_turn_db(
                Some(&world.site.pool),
                PersistSessionTranscript {
                    turn_id: &id,
                    session_key: None,
                    channel_id: Some(&channel),
                    agent_id: Some("lab-agent"),
                    provider: Some(&turn.provider),
                    user_message: &turn.prompt,
                    assistant_message: &text,
                    events: &events,
                    duration_ms: Some(10),
                    turn_started_at_millis: None,
                }
            )
            .await
            .unwrap()
        );
    };
    let counts = async || {
        sqlx::query_as::<_, (i64, i64, i64, i64)>(
            "SELECT (SELECT count(*) FROM projects), (SELECT count(*) FROM project_pipeline_revisions),
                    (SELECT count(*) FROM project_items), (SELECT count(*) FROM stage_runs)",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    let goal = json!({"workspace_id":"lab","goal":"요청대로 구현하고 검사해줘"});
    let definition = draft("preview", thread())["pipeline"].clone();
    let running = request(goal.clone());
    let turn = world.turn().await;
    assert_eq!(
        (turn.provider.as_str(), turn.parent, turn.channel),
        ("claude", 4242, 51000)
    );
    assert!(turn.origin.starts_with("project-draft:"));
    assert_eq!(turn.task()["goal"], goal["goal"]);
    assert!(turn.task()["definition"].is_null());
    assert_eq!(turn.task()["agents"], json!([thread()]));
    let echoed = json!({"definition":definition,"goal":goal["goal"]});
    respond(&world, &turn, echoed).await;
    let first = await_within(running, WAIT_CAP).await.unwrap();
    assert_eq!(first.status, StatusCode::OK, "{}", first.json());
    let preview = first.json();
    assert_eq!(preview["definition"], definition);
    assert_eq!(preview["revision"], Value::Null);
    assert!(
        preview["options"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["value"] == "check")
    );
    assert_eq!(counts().await, (0, 0, 0, 0));

    let mut rejected = definition.clone();
    rejected["roles"]["writer"][0]["agent"] = json!("absent-agent");
    rejected["stages"][1]["run"]["tool"] = json!("absent-tool");
    let running = request(goal.clone());
    let turn = world.turn().await;
    respond(&world, &turn, json!({"definition":rejected})).await;
    let rejected = await_within(running, WAIT_CAP)
        .await
        .unwrap()
        .refused(422, "pipeline_invalid");
    let problems = rejected["context"]["problems"].as_array().unwrap();
    assert!(problems.iter().any(|p| {
        p["at"] == "roles.writer[0]"
            && p["detail"]
                .as_str()
                .unwrap()
                .contains("absent-agent/claude")
    }));
    assert!(problems.iter().any(|p| p["at"] == "stages.check.run.tool"
        && p["detail"].as_str().unwrap().contains("absent-tool")));
    assert_eq!(counts().await, (0, 0, 0, 0));

    let saved = world
        .site
        .done(
            "POST",
            "/projects",
            json!({
                "project":{"id":"preview","workspace_id":"lab","name":"준비","status":"planned"},
                "pipeline":preview["definition"]
            }),
        )
        .await;
    assert_eq!(saved["project"]["status"], "planned");
    assert_eq!(counts().await, (1, 1, 0, 0));

    let goal = json!({"workspace_id":"lab","project_id":"preview","expected_revision":1,"goal":"검사 방법 변경"});
    let running = request(goal.clone());
    let turn = world.turn().await;
    assert_eq!(turn.task()["definition"], definition);
    let mut updated = definition.clone();
    updated["stages"][0]["run"]["brief"] = json!("새로 만든다");
    respond(&world, &turn, json!({"definition":updated})).await;
    let reply = await_within(running, WAIT_CAP).await.unwrap();
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json());
    assert_eq!(reply.json()["revision"], 1);
    assert_eq!(reply.json()["definition"], updated);
    assert_eq!(
        world.site.get("/projects/preview/pipeline").await["pipeline"]["definition"],
        definition
    );
    assert_eq!(counts().await, (1, 1, 0, 0));

    let running = request(goal.clone());
    let turn = world.turn().await;
    world
        .site
        .done(
            "PUT",
            "/projects/preview/pipeline",
            json!({
                "definition":updated,"expected_revision":1,"reason":"직접 변경"
            }),
        )
        .await;
    respond(&world, &turn, json!({"definition":definition})).await;
    await_within(running, WAIT_CAP)
        .await
        .unwrap()
        .refused(409, "pipeline_revision_conflict");
    assert_eq!(
        world.site.get("/projects/preview/pipeline").await["pipeline"]["definition"],
        updated
    );
    assert_eq!(counts().await, (1, 2, 0, 0));
    await_within(request(goal), WAIT_CAP)
        .await
        .unwrap()
        .refused(409, "pipeline_revision_conflict");
    assert!(
        world.quiet(),
        "a stale revision must not start another turn"
    );
    world.site.close().await;
}

#[tokio::test]
async fn a_parent_waiting_for_its_split_items_asks_nothing_and_holds_no_seat_pg() {
    let site = split_site().await;
    site.split(two_items()).await;
    for _ in 0..3 {
        site.plan("big").await;
    }
    let parent = site.item("big").await;
    let runs = site.get("/project-runs").await["runs"].take();
    let mine = runs.as_array().unwrap().iter();
    let mine: Vec<_> = mine
        .filter(|run| run["item_uid"] == parent["uid"])
        .collect();
    assert!(mine.iter().all(|run| run["state"] == "settled"), "{mine:?}");
    assert!(mine.iter().all(|run| run["kind"] != "ask"), "{mine:?}");
    assert_eq!(parent["status"], "running");
    assert_eq!(
        parent["status_reason"]["blocked_by"],
        json!(["big-show", "big-store"])
    );
    let waiting = parent["status_reason"]["waiting"].as_array().unwrap();
    assert!(waiting.iter().all(|by| by["reason"] == "needs"));
    assert_eq!(parent["waiting"], Value::Null);
    site.close().await;
}

#[tokio::test]
async fn a_reopened_split_issue_is_designed_again_before_it_closes_pg() {
    let site = split_site().await;
    site.sql("UPDATE projects SET repo = 'owner/repo', umbrella_issue = 1")
        .await;
    site.sql("UPDATE project_items SET sub_issue = true").await;
    site.split(two_items()).await;
    for id in ["big-store", "big-show"] {
        site.build(id).await;
    }
    site.finish("big", "close", ok(json!({"done": 1}))).await;
    assert_eq!(site.item("big").await["status"], "done");
    let mut issue = child(7);
    issue["body"] = json!("## DoD\n- [x] 재시작해도 목록이 남는다\n- [ ] 화면에 목록이 보인다");
    issue["timelineItems"]["nodes"] =
        json!([{"__typename": "ReopenedEvent", "createdAt": chrono::Utc::now()}]);
    site.synced(&[issue.clone()]).await;
    let sources = site.get("/projects/code/items").await["sources"].take();
    assert_eq!(sources["github"]["error"], Value::Null);
    let parent = site.item("big").await;
    assert_eq!(parent["status"], "running");
    assert_eq!(parent["board_stage"], "design");
    assert_eq!(parent["depends_on"], json!([]));
    assert_eq!(site.item("big-store").await["status"], "done");
    assert_eq!(site.start("/projects/code/items/big", "close").await, None);
    let refused = site.offer(json!([])).await;
    refused.refused(422, "items_invalid");
    let fresh = json!([{"id": "again", "title": "다시 보여 준다", "body": "고친다",
        "acceptance": [{"id": "dod-2", "text": "화면에 목록이 보인다"}],
        "input": {"target_files": ["src/c.rs"], "repeat_reason": "첫 화면을 빠뜨렸다"}}]);
    site.split(fresh).await;
    assert_eq!(site.item("big").await["depends_on"], json!(["big-again"]));
    let after = json!({"id": "after", "title": "재검증 다음 일", "priority": "1",
        "depends_on": ["big"], "required_results": {"big": "다시 검증한 결과"},
        "acceptance": [{"id": "done", "text": "확인한다"}]});
    site.done("POST", "/projects/code/items", after).await;
    assert_eq!(site.item("big").await["released_at"], Value::Null);
    assert_eq!(site.item("after").await["status"], "waiting");
    assert_eq!(site.start("/projects/code/items/big", "close").await, None);
    site.build("big-again").await;
    site.finish("big", "close", ok(json!({"done": 2}))).await;
    assert_eq!(site.item("big").await["status"], "done");
    assert_eq!(site.item("after").await["status"], "ready");
    site.close().await;
}

#[tokio::test]
async fn a_shared_column_is_named_and_only_a_changed_source_stage_offers_an_update_pg() {
    let site = Site::open().await;
    site.shared_projects().await;
    site.sql(
        "INSERT INTO project_items (uid, project_id, id, title, status, board_stage)
         SELECT gen_random_uuid(), 'doc', 'n' || n, 'n', 'ready', 'check' FROM generate_series(1, 3) n",
    )
    .await;
    let shown = site.get("/projects/doc").await["project"].take();
    let board = shown["board"].as_array().unwrap().iter();
    let board: Vec<_> = board.map(|by| (&by["id"], &by["shared"])).collect();
    let (none, named) = (Value::Null, json!("검사 묶음"));
    let ids = ["$todo", "write", "check", "$done"].map(|id| json!(id));
    let expected = [(0, &none), (1, &none), (2, &named), (3, &none)];
    assert_eq!(board, expected.map(|(at, shared)| (&ids[at], shared)));
    assert_eq!(shown["counts"]["total"], 3);

    let path = "/projects/doc/pipeline";
    let mut source = pipeline("checked");
    source["stages"][0]["name"] = json!("새로 만들기");
    site.save_pipeline("base", 1, &source).await;
    assert!(site.get(path).await.get("updates").is_none());
    source["stages"][1]["pass"][0]["value"] = json!(8);
    site.save_pipeline("base", 2, &source).await;
    let offered = site.get(path).await;
    assert_eq!(
        offered["updates"],
        json!([{"name": "검사 묶음", "revision": 3}])
    );
    assert_eq!(
        offered["pipeline"]["definition"]["stages"][1]["pass"][0]["value"],
        5
    );

    site.hide_base().await;
    for read in ["", "/revisions", "/revisions/1"] {
        let shown = site.get(&format!("{path}{read}")).await;
        assert!(shown.get("updates").is_none());
        assert!(shown.to_string().contains("검사 묶음"));
        assert!(!shown.to_string().contains("base"), "{shown}");
    }
    let mut own = offered["pipeline"]["definition"].clone();
    own["stages"][1]["pass"][0]["value"] = json!(1);
    let save = json!({"definition": own, "expected_revision": 1, "reason": "합격선"});
    let refused = site.send("PUT", path, save).await;
    let refused = refused.refused(422, "shared_stage_changed");
    assert!(!refused.to_string().contains("base"), "{refused}");
    site.sql("UPDATE projects SET private = false WHERE id = 'base'")
        .await;

    site.save_pipeline("doc", 1, &with_shared(shared_check("base", 3)))
        .await;
    let raised = site.get(path).await;
    assert!(raised.get("updates").is_none());
    assert_eq!(raised["pipeline"]["uses"][0]["revision"], 3);
    assert_eq!(
        raised["pipeline"]["definition"]["stages"][1]["pass"][0]["value"],
        8
    );
    site.close().await;
}

#[tokio::test]
async fn agent_item_create_requires_acceptance_while_human_draft_stays_allowed_pg() {
    use crate::db::user_sessions::{self, Secret};
    use crate::server::routes::request_actor::OriginRule;

    let site = Site::open().await;
    site.project("code", "checked").await;
    let items = "/projects/code/items";

    for body in [
        json!({"id": "no-acc", "title": "기준 생략", "priority": "1"}),
        json!({
            "id": "empty-acc",
            "title": "기준 비움",
            "priority": "1",
            "acceptance": [],
            "repo": "Owner/Repo",
            "issue_number": 7438,
            "closes_issue": true
        }),
    ] {
        let refused = site
            .send("POST", items, body)
            .await
            .refused(422, "acceptance_required");
        assert_eq!(refused["error"], "완료 기준이 없어요");
    }
    assert_eq!(site.get(items).await["items"], json!([]));

    let [browser, button, session] = std::array::from_fn(|_| Secret::generate());
    let user_sessions::Opened::Created(pair) =
        user_sessions::open_pairing(&site.pool, 1, None, None, &browser.hash, "draft")
            .await
            .unwrap()
    else {
        panic!("fixture pairing was not opened");
    };
    let claimed = user_sessions::claim_dm(
        &site.pool,
        user_sessions::PairingFor::Browser,
        pair.pairing_id,
        1,
        &button.hash,
    );
    assert!(claimed.await.unwrap().is_some());
    user_sessions::press(
        &site.pool,
        user_sessions::PairingFor::Browser,
        &button.hash,
        1,
        true,
    )
    .await
    .unwrap();
    user_sessions::redeem(
        &site.pool,
        (pair.pairing_id, &browser.hash),
        1,
        (&session.hash, true),
    )
    .await
    .unwrap();
    let cookie = format!("adk_user_session={}", session.token);
    let origin = OriginRule::new(|_| Some("https://example.test".into()));
    let human_app = site.app.clone().layer(axum::Extension(origin));
    let request = Request::builder()
        .method(Method::POST)
        .uri(items)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .header(header::COOKIE, &cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"id": "human-draft", "title": "대시보드 초안"}).to_string(),
        ))
        .unwrap();
    let (parts, body) = human_app.oneshot(request).await.unwrap().into_parts();
    let reply = Reply {
        status: parts.status,
        headers: parts.headers,
        bytes: to_bytes(body, 1 << 20).await.unwrap().to_vec(),
    };
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.json());
    assert_eq!(reply.json()["item"]["status"], "draft");

    let held_draft = site
        .done(
            "POST",
            items,
            json!({
                "id": "agent-draft",
                "title": "우선순위 미지정 초안",
                "acceptance": [{"id": "c1", "text": "완료 기준"}]
            }),
        )
        .await;
    assert_eq!(held_draft["item"]["status"], "draft");

    let ready = site
        .done(
            "POST",
            items,
            json!({
                "id": "agent-ready",
                "title": "기준 있는 일감",
                "priority": "1",
                "acceptance": [{"id": "c1", "text": "완료 기준"}],
                "repo": "Owner/Repo",
                "issue_number": 7438,
                "closes_issue": true
            }),
        )
        .await;
    assert_eq!(ready["item"]["status"], "ready");

    site.close().await;
}

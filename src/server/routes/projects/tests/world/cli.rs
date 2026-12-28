use clap::Parser;
use serde_json::{Value, json};

use super::{PASSED, Turn, World, reasons};
use crate::cli::args::Commands;
use crate::cli::project::send;

#[derive(Parser)]
struct Typed {
    #[command(subcommand)]
    command: Commands,
}

impl World {
    pub(crate) async fn cli(&self, line: &str) -> (u16, Value) {
        let typed = Typed::try_parse_from(line.split_whitespace()).unwrap();
        let Commands::Project(args) = typed.command else {
            panic!("{line}")
        };
        let base = format!("http://127.0.0.1:{}", self.port);
        let sent = tokio::task::spawn_blocking(move || send(&base, args));
        sent.await.unwrap().unwrap()
    }

    pub(crate) async fn work(&self, turn: &Turn) -> Value {
        let (_, mut shown) = self.cli(turn.told("run show")).await;
        shown["work"].take()
    }

    pub(crate) async fn submit(&self, turn: &Turn, report: &Value) -> (u16, Value) {
        let report = self.file("report.json", &report.to_string());
        let line = turn.told("run submit").replace("<JSON 파일>", &report);
        self.cli(&line).await
    }

    pub(crate) async fn report(&self, turn: &Turn, report: Value) {
        let (status, reply) = self.submit(turn, &report).await;
        assert_eq!((status, &reply["accepted"]), (200, &json!(true)), "{reply}");
    }

    pub(crate) async fn report_as(&self, model: &str, turn: &Turn, report: Value) {
        let run = turn.origin.trim_start_matches("project-run:");
        let begun = |run: &Value| run["evidence"]["turn_id"] == *turn.origin;
        let path = format!("/project-runs/{run}");
        self.until(&path, "run", begun).await;
        self.record_model(turn, model).await;
        self.report(turn, report).await;
    }

    pub(crate) async fn write(&self, turn: &Turn) -> Value {
        let work = self.work(turn).await;
        let text = [vec!["초안"], reasons(&work)].concat().join(" ");
        let report = json!({"status": "ok", "outputs": {"doc": {"text": text}}});
        self.report(turn, report).await;
        work
    }

    pub(crate) async fn pass(&mut self, project: &str, id: &str) {
        self.add(project, id, "초안").await;
        let turn = self.turn().await;
        assert!(turn.prompt.contains(id), "{}", turn.prompt);
        self.write(&turn).await;
        assert_eq!(self.steps(project, id).await, PASSED);
        assert!(self.quiet());
    }
}

#[tokio::test]
async fn project_status_reads_one_board_with_waiting_links_and_elapsed_time_pg() {
    use super::thread;
    use crate::cli::project::format_status;
    use crate::db::decisions::requests::{
        PublicationOutcome, begin_publication, settle_publication,
    };
    use uuid::Uuid;

    let world = World::open().await;
    world
        .shaped("code", thread(), |body| {
            body["project"]["name"] = json!("진행표")
        })
        .await;
    world.add("code", "ask", "고를 일").await;
    world.add("code", "next", "앞선 결정 뒤 시작").await;
    world.add("code", "plain", "아직 질문 없음").await;

    let asked = world
        .site
        .done(
            "POST",
            "/projects/code/items/ask/ask",
            json!({
                "stage": "make", "question": "고르세요", "options": [
                    {"key": "go", "label": "진행"}, {"key": "no", "label": "아니요"}]
            }),
        )
        .await;
    let run: Uuid = asked["run"]["id"].as_str().unwrap().parse().unwrap();
    let request = Uuid::new_v4();
    let pool = &world.site.pool;
    sqlx::query("INSERT INTO decision_requests (request_id, requester_agent_id, logical_channel_id,
        target_channel_id, request_ref, idempotency_key, payload_sha256, capability_sha256,
        title, context, stage_run_id, created_at)
        VALUES ($1,'lab-agent','1','2','D1','status-k','p','c','고르세요','',$2,NOW()-INTERVAL '75 minutes')")
        .bind(request).bind(run).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO decision_options(request_id, ordinal, label, option_key, detail)
        VALUES ($1,1,'진행','go',''),($1,2,'아니요','no','')",
    )
    .bind(request)
    .execute(pool)
    .await
    .unwrap();
    let read = || world.cli("agentdesk project status 진행표 --json");
    let (status, pending) = read().await;
    assert_eq!(status, 200);
    assert_eq!(pending["project"], json!({"id":"code","name":"진행표"}));
    assert_eq!(pending["items"].as_array().unwrap().len(), 3);
    assert_eq!(pending["items"][0]["decision_request_id"], json!(request));
    assert!(pending["items"][0]["decision_url"].is_null());

    sqlx::query(
        "INSERT INTO decision_forums (guild_id,category_id,forum_name,state,forum_id)
        VALUES ('1','2','시험','ready','3')",
    )
    .execute(pool)
    .await
    .unwrap();
    assert!(
        begin_publication(pool, request, 3, 4, 5, &[])
            .await
            .unwrap()
    );
    assert!(
        settle_publication(
            pool,
            request,
            PublicationOutcome::Disabled {
                thread_id: 6,
                message_id: 7,
            }
        )
        .await
        .unwrap()
    );

    let revision = world.site.get("/projects/code/items/next").await["item"]["revision"].clone();
    world
        .site
        .done(
            "PUT",
            "/projects/code/items/next/waiting",
            json!({
                "expected_item_revision":revision,
                "waiting":{"reason":"blocked","text":"앞선 결정 대기",
                    "condition":{"kind":"decision","request_id":request,"option":"go","owner_device":true}}
            }),
        )
        .await;
    sqlx::query(
        "UPDATE project_items SET stage_entered_at=NOW()-INTERVAL '75 minutes'
        WHERE project_id='code'",
    )
    .execute(pool)
    .await
    .unwrap();

    let (status, posted) = read().await;
    assert_eq!(status, 200);
    let link = "https://discord.com/channels/1/6/7";
    assert_eq!(posted["items"][0]["stage"], "make");
    assert_eq!(posted["items"][0]["blocked_reason"], "고르세요");
    assert!(posted["items"][0]["elapsed_seconds"].as_u64().unwrap() >= 4500);
    for index in [0, 1] {
        assert_eq!(posted["items"][index]["decision_url"], link);
        assert_eq!(
            posted["items"][index]["decision_request_id"],
            json!(request)
        );
    }
    assert!(posted["items"][2]["decision_url"].is_null());
    let plain = format_status(&posted).unwrap();
    assert!(plain.contains("진행표 (code)") && plain.contains("고르세요") && plain.contains(link));

    world
        .shaped("other", thread(), |body| {
            body["project"]["name"] = json!("진행표")
        })
        .await;
    world.add("other", "other", "다른 프로젝트").await;
    assert_eq!(read().await.0, 409);
    let (status, exact) = world.cli("agentdesk project status code").await;
    assert_eq!(status, 200);
    assert_eq!(exact["items"].as_array().unwrap().len(), 3);
    assert_eq!(world.cli("agentdesk project status missing").await.0, 404);

    sqlx::query(
        "INSERT INTO decision_input_events(event_id,kind,source_key,origin,requester_agent_id,
        logical_channel_id,actor_user_id,text_sha256,request_id,option_ordinals)
        VALUES(gen_random_uuid(),'selection','status-s','o','lab-agent','2','1','t',$1,'{1}')",
    )
    .bind(request)
    .execute(pool)
    .await
    .unwrap();
    let (_, selected) = world.cli("agentdesk project status code --json").await;
    assert!(selected["items"][0]["decision_url"].is_null());
    assert_eq!(selected["items"][1]["decision_url"], link);
    assert!(selected["items"][2]["decision_url"].is_null());

    use tower::ServiceExt;
    let denied = world
        .site
        .app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri("/projects/code/status")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), axum::http::StatusCode::UNAUTHORIZED);
    world.site.close().await;
}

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
async fn a_session_command_waits_across_an_engine_restart_until_the_resource_is_free_pg() {
    use super::{SOON, thread};

    let mut world = World::with(|source| {
        source["projects"]["max_agent_runs"] = json!(2);
        source["projects"]["resources"]["land"] = json!(1);
    })
    .await;
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    world.add("code", "one", "초안").await;
    let one = world.turn().await;
    world.add("code", "two", "초안").await;
    let two = world.turn().await;
    let command = |turn: &Turn, action: &str| {
        let submit = turn.told("run submit").replace("run submit", action);
        submit.replace("<JSON 파일>", "land")
    };
    for turn in [&one, &two] {
        let begun = |run: &Value| run["state"] == "started";
        world.until(&turn.run(), "run", begun).await;
    }
    let (status, taken) = world.cli(&command(&one, "run acquire")).await;
    assert_eq!((status, &taken["held"]), (200, &json!(true)), "{taken}");
    let waiting = command(&two, "run acquire");
    let (waited, server) = tokio::join!(world.cli(&waiting), async {
        world.waits("code", "two", "resource").await;
        drop(server);
        let server = world.serve(SOON);
        let (status, freed) = world.cli(&command(&one, "run release")).await;
        assert_eq!((status, &freed["held"]), (200, &json!(false)), "{freed}");
        server
    });
    assert_eq!((waited.0, &waited.1["held"]), (200, &json!(true)));
    world.close(server).await;
}

#[tokio::test]
async fn a_session_command_waits_for_its_computer_to_recover_pg() {
    use super::super::loops::{load_is, ready_input_worker};
    use super::{SOON, thread};
    use crate::services::project_engine::agent::THREADS;

    for explicit in [true, false] {
        let mut world = World::with(|source| {
            source["projects"]["resources"]["land"] = json!(1);
            if explicit {
                source["workspaces"]["lab"]["nodes"] = json!(["here"]);
            }
        })
        .await;
        let node = if explicit { world.node } else { "thread-owner" };
        ready_input_worker(&world.site.pool, world.node, "claude").await;
        if !explicit {
            ready_input_worker(&world.site.pool, node, "claude").await;
        }
        let server = world.serve(SOON);
        world.project("code", thread()).await;
        world.add("code", "one", "초안").await;
        let turn = world.turn().await;
        let run = world
            .until(&turn.run(), "run", |run| run["state"] == "started")
            .await;
        assert_eq!(run["node_id"], if explicit { node } else { THREADS });
        if !explicit {
            sqlx::query(
                "INSERT INTO sessions (session_key, agent_id, provider, thread_channel_id,
                instance_id, status, active_turn_nonce, last_heartbeat)
                VALUES ('project-seat-thread', 'lab-agent', $1, $2, $3, 'turn_active', 'active',
                    (SELECT MAX(started_at) FROM stage_runs) - INTERVAL '1 second')",
            )
            .bind(&turn.provider)
            .bind(turn.channel.to_string())
            .bind(node)
            .execute(&world.site.pool)
            .await
            .unwrap();
            load_is(&world, world.node, 60, 20.0, 600_000).await;
        }
        load_is(&world, node, 5, 20.0, 600_000).await;
        let token = turn.told("run submit").split_whitespace().nth(8).unwrap();
        let path = format!("{}/resource", turn.run());
        let acquire = json!({"token": token, "resource": "land", "action": "acquire"});
        let waiting = world.site.done("POST", &path, acquire.clone()).await;
        assert_eq!(waiting["held"], false);
        assert_eq!(waiting["reason"], "node_strained");
        let item = world.waits("code", "one", "node_strained").await;
        assert_eq!(item["pending"]["reason"], "node_strained");
        assert_eq!(
            item["pending"]["text"],
            "컴퓨터의 메모리나 CPU에 여유가 나기를 기다려요"
        );
        sqlx::query("UPDATE sessions SET status = 'idle', active_turn_nonce = NULL WHERE session_key = 'project-seat-thread'")
            .execute(&world.site.pool)
            .await
            .unwrap();
        let idle = world.site.done("POST", &path, acquire.clone()).await;
        assert_eq!(idle["held"], false);

        load_is(&world, node, 60, 20.0, 600_000).await;
        let command = turn.told("run submit").replace("run submit", "run acquire");
        let command = command.replace("<JSON 파일>", "land");
        let (status, taken) = world.cli(&command).await;
        assert_eq!((status, &taken["held"]), (200, &json!(true)));
        assert!(taken["reason"].is_null());
        load_is(&world, node, 60, 100.0, 600_000).await;
        let again = world.site.done("POST", &path, acquire).await;
        assert_eq!(again["held"], true);
        assert!(again["reason"].is_null());
        world.close(server).await;
    }
}

#[tokio::test]
async fn project_status_reads_one_board_with_waiting_links_and_elapsed_time_pg() {
    use super::thread;
    use crate::cli::project::format_status;
    use crate::db::decision_forums::{self, ForumState};

    let world = World::open().await;
    world
        .shaped("code", thread(), |body| {
            body["project"]["name"] = json!("진행표")
        })
        .await;
    world.add("code", "ask", "고를 일").await;

    world
        .site
        .done(
            "POST",
            "/projects/code/items/ask/ask",
            json!({
                "stage": "make", "question": "고르세요", "options": [
                    {"key": "go", "label": "진행", "recommendation_percent":50},
                    {"key": "no", "label": "아니요", "recommendation_percent":50}]
            }),
        )
        .await;
    super::super::tick_engine(&world, Some(world.bots()))
        .tick(&world.site.config)
        .await
        .unwrap();
    let question = world.question("code", "ask").await;
    let request = world.request(&question).await.request_id;
    let pool = &world.site.pool;
    world.add("code", "next", "앞선 결정 뒤 시작").await;
    let title = "긴 일감 ".repeat(17);
    world.add("code", "plain", title.trim()).await;
    let read = || world.cli("agentdesk project status 진행표 --json");
    let (status, pending) = read().await;
    assert_eq!(status, 200);
    assert_eq!(pending["project"], json!({"id":"code","name":"진행표"}));
    assert_eq!(pending["items"].as_array().unwrap().len(), 3);
    assert_eq!(pending["items"][0]["decision_request_id"], json!(request));
    assert!(pending["items"][0]["decision_url"].is_null());

    decision_forums::store(pool, 1, 2, "시험", &ForumState::Ready("3".into()))
        .await
        .unwrap();
    world.site.publish_question(request).await;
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
        WHERE project_id='code' AND id='plain'",
    )
    .execute(pool)
    .await
    .unwrap();

    let (status, posted) = read().await;
    assert_eq!(status, 200);
    let link = format!(
        "https://discord.com/channels/1/{}/7",
        request.as_u64_pair().1
    );
    assert_eq!(posted["items"][0]["stage"], "make");
    assert_eq!(posted["items"][0]["blocked_reason"], "고르세요");
    assert_eq!(posted["items"][2]["title"], title.trim());
    assert!(posted["items"][2]["elapsed_seconds"].as_u64().unwrap() >= 4500);
    for index in [0, 1] {
        assert_eq!(posted["items"][index]["decision_url"], link);
        assert_eq!(
            posted["items"][index]["decision_request_id"],
            json!(request)
        );
    }
    assert!(posted["items"][2]["decision_url"].is_null());
    let plain = format_status(&posted).unwrap();
    assert!(plain.contains("진행표 (code)") && plain.contains("고르세요") && plain.contains(&link));
    assert!(plain.contains('…') && !plain.contains(title.trim()));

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

    assert!(matches!(
        world.choose(&question, "go").await,
        crate::db::decisions::discussion::Admission::Recorded(_)
    ));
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

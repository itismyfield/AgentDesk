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

struct Chat {
    agent: &'static str,
    channel: u64,
    nonce: String,
}

impl Chat {
    async fn open(world: &World, agent: &'static str, channel: u64) -> Self {
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let owner = test_support::owner(&channel.to_string());
        let hosted = test_support::record(&owner, &nonce, HostedState::Bound);
        test_support::insert_session(&world.site.pool, &hosted).await;
        let chat = Self {
            agent,
            channel,
            nonce,
        };
        let begin = "UPDATE sessions SET agent_id = $2, status = 'turn_active',
                         instance_id = 'test-node' WHERE channel_id = $1";
        sqlx::query(begin)
            .bind(channel.to_string())
            .bind(agent)
            .execute(&world.site.pool)
            .await
            .unwrap();
        chat
    }

    async fn change(&self, world: &World, sql: &'static str) {
        let changed = sqlx::query(sql).bind(self.channel.to_string());
        let changed = changed.execute(&world.site.pool).await.unwrap();
        assert_eq!(changed.rows_affected(), 1, "{sql}");
    }

    async fn ask(&self, world: &World, agent: &str, action: &str, name: &str) -> (u16, Value) {
        use tower::ServiceExt;
        let body = json!({"execution": self.nonce, "resource": name, "action": action});
        let request = axum::http::Request::post("/project-runs/session/resource")
            .header("authorization", format!("Bearer {}", super::super::TOKEN))
            .header("content-type", "application/json")
            .header("x-agent-id", agent)
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let reply = world.site.app.clone().oneshot(request).await.unwrap();
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), 1 << 20).await;
        (status, serde_json::from_slice(&bytes.unwrap()).unwrap())
    }

    async fn holds(&self, world: &World) -> bool {
        let (status, reply) = self.ask(world, self.agent, "acquire", "land").await;
        assert_eq!(status, 200, "{reply}");
        reply["held"] == true
    }

    async fn leaves(&self, world: &World) {
        let (status, reply) = self.ask(world, self.agent, "release", "land").await;
        assert_eq!((status, &reply["held"]), (200, &json!(false)), "{reply}");
    }
}

#[tokio::test]
async fn runs_and_agent_sessions_take_one_seat_in_the_order_they_came_pg() {
    use super::{SOON, TestEnvVarGuard, headless, pending, thread};
    use crate::db::dispatched_sessions::recorded_turn::BootTurn;
    use crate::domain::provider::ProviderKind;

    let mut world = World::with(|source| {
        source["projects"]["max_agent_runs"] = json!(2);
        source["projects"]["resources"]["land"] = json!(1);
        source["workspaces"]["lab"]["tools"]["land"]["resource"] = json!("land");
    })
    .await;
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    let mut turns = Vec::new();
    for (id, title) in [("one", "첫 일감"), ("two", "둘째 일감")] {
        world.add("code", id, title).await;
        let turn = world.turn().await;
        let begun = |run: &Value| run["state"] == "started";
        world.until(&turn.run(), "run", begun).await;
        turns.push(turn);
    }
    let run = async |world: &World, turn: &Turn, action: &str| {
        let path = format!("{}/resource", turn.run());
        let token = turn.told("run submit").split_whitespace();
        let token = token.skip_while(|word| *word != "--token").nth(1).unwrap();
        let body = json!({"token": token, "resource": "land", "action": action});
        world.site.done("POST", &path, body).await
    };
    let first = Chat::open(&world, "lab-agent", 940_000_000_000_000_001).await;
    let second = Chat::open(&world, "loose", 940_000_000_000_000_002).await;

    assert_eq!(run(&world, &turns[0], "acquire").await["held"], true);
    let (status, waiting) = first.ask(&world, "lab-agent", "acquire", "land").await;
    assert_eq!((status, &waiting["held"]), (200, &json!(false)));
    assert_eq!(waiting["holders"], "일감 ‘첫 일감’");
    assert_eq!(run(&world, &turns[1], "acquire").await["held"], false);
    assert!(!second.holds(&world).await);

    for (agent, name, status, reason) in [
        ("loose", "land", 409, "session_mismatch"),
        ("lab-agent", "nowhere", 422, "resource_unknown"),
    ] {
        let (given, reply) = first.ask(&world, agent, "acquire", name).await;
        let given = (given, &reply["context"]["reason"]);
        assert_eq!(given, (status, &json!(reason)), "{reply}");
    }
    let unknown = Chat {
        nonce: "0".repeat(32),
        ..Chat::open(&world, "lab-agent", 940_000_000_000_000_003).await
    };
    let (status, reply) = unknown.ask(&world, "lab-agent", "acquire", "land").await;
    let given = (status, &reply["context"]["reason"]);
    assert_eq!(given, (409, &json!("session_not_live")), "{reply}");

    let context = world.tools.path().join(format!("{}.json", first.nonce));
    let context =
        TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_BINDING_CONTEXT", &context);
    let (waited, ()) = tokio::join!(
        world.cli("agentdesk project run acquire land --agent lab-agent"),
        async {
            assert_eq!(run(&world, &turns[0], "release").await["held"], false);
            assert!(!second.holds(&world).await);
            assert_eq!(run(&world, &turns[1], "acquire").await["held"], false);
        }
    );
    assert_eq!((waited.0, &waited.1["held"]), (200, &json!(true)));
    drop(context);
    assert!(first.holds(&world).await);
    let two = world.waits("code", "two", "resource").await;
    let text = two["pending"]["text"].as_str().unwrap();
    assert!(text.contains("에이전트 ‘lab-agent’ 세션"), "{text}");

    first
        .change(
            &world,
            "UPDATE sessions SET hosted_execution = jsonb_set(hosted_execution, '{state}', '\"retired\"')
             WHERE channel_id = $1",
        )
        .await;
    assert!(!second.holds(&world).await);
    assert_eq!(run(&world, &turns[1], "acquire").await["held"], true);
    assert!(!second.holds(&world).await);
    assert_eq!(run(&world, &turns[1], "release").await["held"], false);
    assert!(second.holds(&world).await);

    let third = Chat::open(&world, "lab-agent", 940_000_000_000_000_004).await;
    for action in ["acquire", "release"] {
        let (status, reply) = second.ask(&world, "lab-agent", action, "land").await;
        let given = (status, &reply["context"]["reason"]);
        assert_eq!(given, (409, &json!("session_mismatch")), "{reply}");
        assert!(!third.holds(&world).await);
    }

    drop(server);
    let pool = &world.site.pool;
    let hash = sqlx::query_scalar::<_, String>(
        "SELECT discord_token_hash FROM sessions WHERE channel_id = $1",
    );
    let hash = hash
        .bind(second.channel.to_string())
        .fetch_one(pool)
        .await
        .unwrap();
    let booted = BootTurn::local_pg(pool, "test-node", &ProviderKind::Claude, &hash);
    for turn in booted.await.unwrap() {
        turn.settle_pg(pool).await.unwrap();
    }
    let server = world.serve(SOON);
    assert!(!third.holds(&world).await);

    let rested = "UPDATE sessions SET resource_seat = jsonb_set(resource_seat, '{rested_at}',
                      to_jsonb(clock_timestamp() - INTERVAL '61 minutes')) WHERE channel_id = $1";
    let works = "UPDATE sessions SET status = 'turn_active' WHERE channel_id = $1";
    let rests = "UPDATE sessions SET status = 'idle' WHERE channel_id = $1";
    second.change(&world, rested).await;
    second.change(&world, works).await;
    assert!(!third.holds(&world).await);
    second.change(&world, rests).await;
    assert!(!third.holds(&world).await);
    second.change(&world, rested).await;
    assert!(third.holds(&world).await);

    world.answers("land-tool-job", &pending(json!({"job": 1})));
    world
        .shaped("tools", headless(), |body| {
            body["pipeline"]["stages"] = json!([
                {"id":"land","name":"착지","run":{"tool":"land"},"outputs":{"main":"data"}}
            ]);
        })
        .await;
    world.add("tools", "tool-job", "도구 일감").await;
    world.waits("tools", "tool-job", "resource").await;
    assert!(!second.holds(&world).await);
    third.leaves(&world).await;
    assert!(!second.holds(&world).await);
    world.reached("land-tool-job", 1).await;
    assert!(!second.holds(&world).await);
    let done = json!({"status": "ok", "outputs": {"main": 1}});
    world.answers("land-tool-job", &done);
    world.status("tools", "tool-job", "done").await;
    assert!(second.holds(&world).await);

    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, last_heartbeat_at)
         VALUES ('test-node', clock_timestamp() - INTERVAL '61 minutes')",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    assert!(third.holds(&world).await);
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
            "컴퓨터의 메모리에 여유가 나기를 기다려요"
        );
        sqlx::query("UPDATE sessions SET status = 'idle', active_turn_nonce = NULL WHERE session_key = 'project-seat-thread'")
            .execute(&world.site.pool)
            .await
            .unwrap();
        let idle = world.site.done("POST", &path, acquire.clone()).await;
        assert_eq!(idle["held"], false);
        let chat = Chat::open(&world, "lab-agent", 940_000_000_000_000_005).await;
        sqlx::query("UPDATE sessions SET instance_id = $2 WHERE channel_id = $1")
            .bind(chat.channel.to_string())
            .bind(node)
            .execute(&world.site.pool)
            .await
            .unwrap();
        let (status, short) = chat.ask(&world, "lab-agent", "acquire", "land").await;
        let given = (status, &short["held"], &short["reason"]);
        assert_eq!(given, (200, &json!(false), &json!("node_strained")));
        let roomy = Chat::open(&world, "loose", 940_000_000_000_000_006).await;
        assert!(roomy.holds(&world).await);
        roomy.leaves(&world).await;

        load_is(&world, node, 60, 100.0, 600_000).await;
        let command = turn.told("run submit").replace("run submit", "run acquire");
        let command = command.replace("<JSON 파일>", "land");
        let (status, taken) = world.cli(&command).await;
        assert_eq!((status, &taken["held"]), (200, &json!(true)));
        assert!(taken["reason"].is_null());
        let (_, full) = chat.ask(&world, "lab-agent", "acquire", "land").await;
        let given = (&full["held"], &full["reason"], &full["holders"]);
        let holders = json!("일감 ‘초안’");
        assert_eq!(given, (&json!(false), &json!("resource"), &holders));
        load_is(&world, node, 5, 100.0, 600_000).await;
        let again = world.site.done("POST", &path, acquire).await;
        assert_eq!(again["held"], true);
        assert!(again["reason"].is_null());
        let release = json!({"token": token, "resource": "land", "action": "release"});
        let released = world.site.done("POST", &path, release).await;
        assert!(released["reason"].is_null());
        assert!(!chat.holds(&world).await);
        load_is(&world, node, 60, 100.0, 600_000).await;
        assert!(chat.holds(&world).await);
        load_is(&world, node, 5, 100.0, 600_000).await;
        assert!(chat.holds(&world).await);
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

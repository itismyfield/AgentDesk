use std::collections::BTreeSet;
use std::fs::File;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::super::{AppState, domains};
use crate::config::Config;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::project_engine::retention::sweep;
#[cfg(unix)]
use crate::test_support::wait::{WAIT_CAP, poll_within};

mod board;
#[cfg(unix)]
mod loops;
#[cfg(unix)]
mod owner_channel;
#[cfg(unix)]
mod rules;
#[cfg(unix)]
mod waits;
#[cfg(unix)]
mod world;

#[test]
fn lane_commands_are_bound_to_one_run_turn_and_sequence() {
    use super::items::ItemAction;
    use crate::domain::pipeline::{Run, State};
    let id = uuid::Uuid::new_v4();
    let mut run = Run {
        id,
        state: State::Started,
        evidence: json!({"turn_id":"one","lane_role":"review"}),
        ..Run::default()
    };
    let send = |run: &mut Run, turn: &str, seq: u64| {
        let request = json!({"run":id,"turn":turn,"seq":seq,"lane":"send","text":"check"});
        let ItemAction::Lane(command) = serde_json::from_value(request).unwrap() else {
            panic!()
        };
        command.apply(run)
    };
    assert!(send(&mut run, "older", 1).is_err());
    assert!(send(&mut run, "one", 2).is_err());
    let mut other = Run {
        id: uuid::Uuid::new_v4(),
        ..run.clone()
    };
    assert!(send(&mut other, "one", 1).is_err());
    send(&mut run, "one", 1).unwrap();
    assert!(send(&mut run, "one", 1).is_err());
    assert!(
        serde_json::from_value::<ItemAction>(json!({
            "run":id,"turn":"one","lane":"send","text":"ok","seq":1,"allow":true
        }))
        .is_err()
    );
    assert!(matches!(
        serde_json::from_value::<ItemAction>(json!({
            "action":"cancel","reason":"withdraw"
        })),
        Ok(ItemAction::Standard { .. })
    ));
}

fn cloud_configuration() -> Value {
    let mut source: Value = serde_yaml::from_str(FIXTURE).unwrap();
    let lab = &mut source["workspaces"]["lab"];
    lab["nodes"] = json!(["runner"]);
    lab["tools"]["cloud-adapter"] = json!({"argv":["cloud.sh"]});
    lab["tools"]["cloud-alias"] = json!({"argv":["cloud.sh","normal"]});
    lab["clouds"] = json!({
        "sim": {"provider":"claude","tool":"cloud-adapter","seats":1,
            "repos":["Owner/Repo"],"stages":["implement"]}
    });
    source
}

#[test]
fn cloud_results_refuse_secret_values_but_keep_ordinary_code() {
    use crate::services::project_engine::work::holds_secret_value;
    for code in [
        "fn holds(run: &Run, token: &str) { let passed = report.ok(); }",
        "author = \"Team\" # A basic example for msg.content_type_2_header",
        "let url = format!(\"postgres://{user}:{password}@{host}\");",
    ] {
        assert!(!holds_secret_value(code), "{code}");
    }
    let tail = "0123456789abcdefghij";
    for secret in [
        format!("value = \"{}{tail}\"", "ghp_"),
        format!("\\n{}{tail}", "ghp_"),
        format!("{}{}", "AKIA", &tail[..16].to_uppercase()),
        format!("postgres://app:{tail}@db.example/app"),
        format!("-----BEGIN {} KEY-----", "PRIVATE"),
    ] {
        assert!(holds_secret_value(&secret), "{secret}");
    }
}

#[test]
fn cloud_configuration_is_opt_in_and_the_adapter_is_dedicated() {
    let source = cloud_configuration();
    let mut config = Config::default();
    config.projects = serde_json::from_value(source["projects"].clone()).unwrap();
    config.workspaces = serde_json::from_value(source["workspaces"].clone()).unwrap();
    crate::config::validate_config(&config).unwrap();
    let space = &config.workspaces["lab"];
    let mut local_only = space.clone();
    local_only.clouds.clear();
    assert!(
        serde_json::to_value(&local_only)
            .unwrap()
            .get("clouds")
            .is_none()
    );
    assert_eq!(local_only.tool_hash("write"), space.tool_hash("write"));
    assert_eq!(space.tool_hash("cloud-adapter"), None);
    assert!(space.cloud_tool_hash("sim").is_some());
    assert!(!space.regular_tools().contains_key("cloud-adapter"));
    assert!(!space.regular_tools().contains_key("cloud-alias"));
    let joined: crate::config::WorkspaceConfig =
        serde_json::from_value(serde_json::to_value(space).unwrap()).unwrap();
    assert_eq!(&joined, space);

    for (field, value) in [
        ("repos", json!([])),
        ("repos", json!(["*"])),
        ("repos", json!(["Owner/*"])),
        ("provider", json!("unknown")),
        ("tool", json!("absent")),
        ("seats", json!(0)),
        ("stages", json!([])),
    ] {
        let mut bad = source.clone();
        bad["workspaces"]["lab"]["clouds"]["sim"][field] = value;
        let mut test = config.clone();
        test.workspaces = serde_json::from_value(bad["workspaces"].clone()).unwrap();
        assert!(crate::config::validate_config(&test).is_err(), "{field}");
    }
    let mut test = config.clone();
    test.workspaces.get_mut("lab").unwrap().nodes = vec!["cloud:sim".into()];
    assert!(crate::config::validate_config(&test).is_err());
    let mut test = config.clone();
    test.cluster.instance_id = Some("cloud:sim".into());
    assert!(crate::config::validate_config(&test).is_err());
    let mut test = config.clone();
    test.workspaces.insert("other".into(), space.clone());
    assert!(crate::config::validate_config(&test).is_err());
}

#[tokio::test]
async fn cloud_prompt_only_collects_permitted_issue_fields_pg() {
    use crate::db::projects::runs;
    use crate::domain::pipeline::{Definition, Executor, Kind, Run, Verdict};
    use crate::services::project_engine::work::cloud_request;

    let site = Site::of(&cloud_configuration()).await;
    let project = json!({"id":"doc","workspace_id":"lab","name":"doc","status":"active"});
    let mut broken = pipeline("checked");
    broken["stages"][0]["run"]["tool"] = json!("cloud-adapter");
    site.send(
        "POST",
        "/projects",
        json!({"project":project,"pipeline":broken}),
    )
    .await
    .refused(422, "pipeline_invalid");
    site.done(
        "POST",
        "/projects",
        json!({"project":project,"pipeline":pipeline("checked")}),
    )
    .await;
    let item = json!({"id":"fix","title":"small fix","body":"Implement the fix","priority":"1",
        "acceptance":[{"id":"done","text":"works"}]});
    site.done("POST", "/projects/doc/items", item).await;
    let uid: uuid::Uuid = site.get("/projects/doc/items/fix").await["item"]["uid"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let mut conn = site.pool.acquire().await.unwrap();
    let mut open = runs::open(&mut conn, uid, false, &site.config.workspaces)
        .await
        .unwrap();
    drop(conn);
    open.item.repo = Some("Owner/Repo".into());
    open.item.issue_number = Some(21);
    open.case.definition = serde_json::from_value::<Definition>(json!({
        "pipeline":"cloud",
        "roles":{"maker":[{"agent":"lab-agent","provider":"claude"}]},
        "stages":[{"id":"implement","name":"Implement","timeout_min":15,
            "run":{"agent":"maker","brief":"Make the fix"},"outputs":{"commit":"commit"}}]
    }))
    .unwrap();
    let stage = open.case.definition.stage("implement").unwrap().clone();
    let candidate = open.case.definition.roles["maker"][0].clone();
    let cloud = open.workspace().unwrap().clouds["sim"].clone();
    let run = Run {
        stage_id: stage.id.clone(),
        kind: Kind::Work,
        executor: Executor::Agent(candidate.clone()),
        evidence: json!({"token":"sensitive-submit"}),
        ..Default::default()
    };
    let ask = |open: &runs::Open| cloud_request(open, &stage, &candidate, &cloud, Some(&run));
    let plain = ask(&open).unwrap();
    assert_eq!(plain["repo"], "Owner/Repo");
    assert_eq!(plain["body"], "Implement the fix");
    assert!(plain.get("input").is_none());
    assert!(!plain.to_string().contains("sensitive-submit"));
    assert!(cloud_request(&open, &stage, &candidate, &cloud, None).is_some());

    open.case.spec.body = "sensitive-submit".into();
    assert!(ask(&open).is_none());
    open.case.spec.body = "Implement the fix".into();
    open.item.repo = Some("Other/Repo".into());
    assert!(ask(&open).is_none());
    open.item.repo = Some("Owner/Repo".into());
    open.project.private = true;
    assert!(ask(&open).is_none());
    open.project.private = false;
    open.case.spec.input = json!({"note":"human note"});
    assert!(ask(&open).is_none());
    open.case.spec.input = Value::Null;
    for unsafe_text in [
        "http://127.0.0.1:4300",
        concat!("https://runner", ".local"),
        concat!("/home", "/worker/log"),
        "Authorization: Bearer test-secret-value",
    ] {
        open.case.spec.body = unsafe_text.into();
        assert!(ask(&open).is_none(), "{unsafe_text}");
    }
    open.case.spec.body = "Implement the fix".into();
    open.case.runs.push(Run {
        verdict: Some(Verdict {
            comment: Some("private decision".into()),
            ..Default::default()
        }),
        ..Default::default()
    });
    assert!(ask(&open).is_none());
    open.case.runs.pop();
    assert!(ask(&open).is_some());

    use crate::domain::pipeline::{Failure, Outcome, Ref, State};
    let source = uuid::Uuid::new_v4();
    let held = uuid::Uuid::new_v4();
    let failure = Failure {
        class: "default".into(),
        from: Some(source),
        reasons: vec!["Review found a failed check".into()],
        ..Default::default()
    };
    open.case.definition = serde_json::from_value(json!({
        "pipeline":"cloud","roles":{"maker":[{"agent":"lab-agent","provider":"claude"}]},
        "stages":[{"id":"implement","name":"Implement","timeout_min":15,
            "run":{"agent":"maker","brief":"Make the fix"},"outputs":{"commit":"commit"}},
            {"id":"review","name":"Review","judges":"implement",
            "run":{"agent":"maker","brief":"Verify"},"on_fail":"implement","criteria":"acceptance"}]
    }))
    .unwrap();
    let mut review = Run {
        id: source,
        stage_id: "review".into(),
        pipeline_revision_id: open.case.revision_id,
        executor: Executor::Agent(candidate.clone()),
        state: State::Settled,
        outcome: Some(Outcome::Failed),
        started_at: Some(open.case.now),
        failures: Some(vec![failure.clone()]),
        verdict: Some(Verdict {
            report: json!({"status":"failed"}),
            ..Default::default()
        }),
        ..Default::default()
    };
    review.input.refs.push(Ref {
        stage: "implement".into(),
        key: "".into(),
        output: "commit".into(),
        hash: "0".repeat(40),
        run_id: held,
    });
    open.case.runs.push(Run {
        id: held,
        stage_id: "implement".into(),
        executor: Executor::Agent(candidate.clone()),
        state: State::Settled,
        outcome: Some(Outcome::Rejected),
        failures: Some(vec![failure.clone()]),
        ..Default::default()
    });
    open.case.runs.push(review.clone());
    let request = cloud_request(&open, &stage, &candidate, &cloud, None).unwrap();
    assert_eq!(request["feedback"], json!(["Review found a failed check"]));
    for replacement in [
        Run {
            kind: Kind::Triage,
            ..review.clone()
        },
        Run {
            executor: Executor::Decision,
            ..review.clone()
        },
        Run {
            failures: None,
            ..review.clone()
        },
        Run {
            id: uuid::Uuid::new_v4(),
            ..review.clone()
        },
    ] {
        open.case.runs[1] = replacement;
        assert!(cloud_request(&open, &stage, &candidate, &cloud, None).is_none());
        assert!(ask(&open).is_none());
    }
    site.close().await;
}

const TOKEN: &str = "projects-test-token";
const FIXTURE: &str = include_str!("../../../../../tests/fixtures/pipeline/store.yaml");

struct Site {
    db: TestPostgresDb,
    pool: sqlx::PgPool,
    config: Arc<Config>,
    state: AppState,
    app: Router,
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap()
    }

    fn refused(&self, status: u16, reason: &str) -> Value {
        let body = self.json();
        let given = (self.status.as_u16(), &body["context"]["reason"]);
        assert_eq!(given, (status, &json!(reason)), "{body}");
        body
    }
}

fn pipeline(name: &str) -> Value {
    serde_yaml::from_str::<Value>(FIXTURE).unwrap()["pipelines"][name].clone()
}

impl Site {
    async fn open() -> Self {
        Self::of(&serde_yaml::from_str(FIXTURE).unwrap()).await
    }

    async fn of(source: &Value) -> Self {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query(
            "INSERT INTO agents (id, name, provider, discord_channel_id)
             VALUES ('lab-agent', 'Lab', 'claude', '4242'), ('mute', 'Mute', 'claude', NULL),
                    ('loose', 'Loose', 'claude', '4343')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO github_repos (id) VALUES ('Owner/Repo')")
            .execute(&pool)
            .await
            .unwrap();
        let mut config = Config::default();
        config.server.auth_token = Some(TOKEN.into());
        if let Some(port) = source["server"]["port"].as_u64() {
            config.server.port = port as u16;
        }
        let base = source["cluster"]["api_base_url"].as_str();
        config.cluster.api_base_url = base.map(str::to_owned);
        config.projects = serde_json::from_value(source["projects"].clone()).unwrap();
        config.workspaces = serde_json::from_value(source["workspaces"].clone()).unwrap();
        if let Some(agents) = source.get("agents") {
            config.agents = serde_json::from_value(agents.clone()).unwrap();
        }
        if let Some(channels) = source.get("secretary_channels") {
            config.discord.secretary_channels = serde_json::from_value(channels.clone()).unwrap();
        }
        let config = Arc::new(config);
        let broadcast_tx = crate::eventbus::new_broadcast();
        let state = AppState {
            pg_pool: Some(pool.clone()),
            config: config.clone(),
            batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
            broadcast_tx,
            health_registry: None,
            cluster_instance_id: Some("here".into()),
        };
        let app = domains::admin::router(state.clone())
            .merge(domains::runtime::project_runs(state.clone()))
            .merge(domains::analytics::router(state.clone()))
            .with_state(state.clone());
        Self {
            db,
            pool,
            config,
            state,
            app,
        }
    }

    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }

    async fn raw(&self, method: Method, path: &str, agent: bool, body: Body) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
            .header(header::CONTENT_TYPE, "application/json");
        if agent {
            request = request.header("x-agent-id", "lab-agent");
        }
        let request = request.body(body).unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        Reply {
            status: parts.status,
            headers: parts.headers,
            bytes: to_bytes(body, 1 << 20).await.unwrap().to_vec(),
        }
    }

    async fn send(&self, method: &str, path: &str, body: Value) -> Reply {
        let method = method.parse().unwrap();
        self.raw(method, path, true, Body::from(body.to_string()))
            .await
    }

    async fn get(&self, path: &str) -> Value {
        let reply = self.raw(Method::GET, path, false, Body::empty()).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.json());
        reply.json()
    }

    async fn done(&self, method: &str, path: &str, body: Value) -> Value {
        let reply = self.send(method, path, body).await;
        assert!(reply.status.is_success(), "{path}: {}", reply.json());
        reply.json()
    }

    async fn start(&self, item: &str, stage: &str) -> Option<Value> {
        use crate::db::projects::runs;
        let uid = self.get(item).await["item"]["uid"].take();
        let uid: uuid::Uuid = uid.as_str().unwrap().parse().unwrap();
        let seat = runs::Seat {
            only: Some((stage, "")),
            seat: true,
            pick: None,
            load: &|_, _, _| Ok(0),
        };
        runs::plan(&self.pool, &self.config.workspaces, uid, seat, "server")
            .await
            .unwrap();
        sqlx::query_scalar(
            r#"UPDATE stage_runs SET evidence = evidence || '{"token":"held"}'
               WHERE item_uid = $1 AND stage_id = $2 AND state <> 'settled'
                 AND executor->>'type' <> 'decision'
               RETURNING to_jsonb(stage_runs)"#,
        )
        .bind(uid)
        .bind(stage)
        .fetch_optional(&self.pool)
        .await
        .unwrap()
    }

    async fn settle(&self, id: &Value, report: Value) -> Value {
        let path = format!("/project-runs/{}/result", id.as_str().unwrap());
        self.done("POST", &path, json!({"token": "held", "report": report}))
            .await
    }
}

#[cfg(unix)]
#[tokio::test]
async fn landing_requires_measurements_from_the_registered_verifier_pg() {
    let world = world::World::with(|source| {
        source["workspaces"]["lab"]["landing_rules"] =
            json!({"tools": ["land"], "verifier": "check", "input": "make.doc"});
        source["workspaces"]["lab"]["tools"]["check"]["measures"] =
            json!(["score", "production_scale", "workload_size", "before_after"]);
    })
    .await;
    let server = world.serve(world::SOON);
    world.project("proof", world::headless()).await;
    let mut issue = board::child(7);
    issue["labels"]["nodes"] = json!([
        {"name":"priority:P1"}, {"name":"measure:speed"}, {"name":"measure:memory"}
    ]);
    world.answers(
        "check-issue-7",
        &json!({"status":"ok", "measures":{
            "score":1, "production_scale":true, "workload_size":50_000,
            "before_after":{"latency_ms":{"before":15,"after":10},"memory_bytes":{"before":4096}}
        }}),
    );
    world.site.synced(&[issue]).await;
    world.shaped("indirect", world::headless(), |body| {
        let stages = &mut body["pipeline"]["stages"];
        stages[1]["judges"] = json!("other");
        stages[1]["needs"] = json!(["make"]);
        stages[2]["needs"] = json!(["make", "other"]);
        stages.as_array_mut().unwrap().push(json!({
            "id": "other", "name": "별도 산출물", "run": {"tool": "skip"}, "outputs": {"note": "data"}
        }));
    }).await;
    world.answers(
        "skip-indirect",
        &json!({"status": "ok", "outputs": {"note": "별도"}}),
    );
    let declared = json!({"landing_metrics": ["latency_ms"]});
    let complete = json!({
        "score": 1, "production_scale": true, "workload_size": 50_000,
        "before_after": {"latency_ms": {"before": 15.0, "after": 10.0}}
    });
    for (id, input, reply, failure) in [
        (
            "issue-7",
            json!({"landing_metrics":["latency_ms","memory_bytes"]}),
            Value::Null,
            Some("landing_numbers_missing: memory_bytes.after"),
        ),
        ("unclassified", json!({}), json!({"score": 1}), None),
        (
            "exempt",
            json!({"landing_metrics":[]}),
            json!({"score":1}),
            None,
        ),
        (
            "malformed",
            json!({"landing_metrics": "latency_ms"}),
            json!({"score": 1}),
            Some("landing_metrics_invalid"),
        ),
        (
            "missing",
            declared.clone(),
            json!({"score": 1, "production_scale": true, "workload_size": 50_000}),
            Some("landing_numbers_missing"),
        ),
        (
            "small",
            declared.clone(),
            json!({"score": 1, "production_scale": false, "workload_size": 2,
            "before_after": {"latency_ms": {"before": 15.0, "after": 10.0}}}),
            Some("landing_production_scale_missing"),
        ),
        (
            "indirect",
            declared.clone(),
            complete.clone(),
            Some("landing_measurement_missing"),
        ),
        ("complete", declared, complete, None),
    ] {
        let item = if id == "issue-7" {
            world.site.get("/projects/proof/items/issue-7").await
        } else {
            world.answers(
                &format!("check-{id}"),
                &json!({"status": "ok", "measures": reply}),
            );
            let project = if id == "indirect" { id } else { "proof" };
            world
                .site
                .done(
                    "POST",
                    &format!("/projects/{project}/items"),
                    json!({
                        "id": id, "title": "초안", "priority": "1",
                        "acceptance": [{"id": "done", "text": "된다"}],
                        "input": input,
                    }),
                )
                .await
        };
        if let Some(failure) = failure {
            world
                .until("/project-runs", "runs", |runs| {
                    runs.as_array().unwrap().iter().any(|run| {
                        run["item_uid"] == item["item"]["uid"]
                            && run["stage_id"] == "land"
                            && run["outcome"] == "errored"
                            && run["evidence"]["error"]
                                .as_str()
                                .is_some_and(|why| why.contains(failure))
                    })
                })
                .await;
            assert!(world.calls(&format!("land-{id}")).is_empty());
        } else {
            assert_eq!(world.steps("proof", id).await, world::PASSED);
            world.called(&format!("land-{id}"), 1).await;
            let runs = world.runs(&item["item"]).await;
            let land = runs.iter().find(|run| run["stage_id"] == "land").unwrap();
            assert_eq!(
                land["evidence"]["landing_metrics"] == "unknown",
                id == "unclassified"
            );
        }
        let calls = world.reached(&format!("check-{id}"), 1).await;
        let checked: Vec<_> = calls.iter().map(|by| &by["runs"][0]).collect();
        let runs: BTreeSet<_> = checked.iter().map(|run| run["run_id"].as_str()).collect();
        assert_eq!(runs.len(), checked.len(), "{calls:?}");
        for run in checked {
            assert_eq!(run["item"]["landing_metrics"], input["landing_metrics"]);
        }
    }
    world.close(server).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_paused_tool_frees_the_project_seat_in_the_same_tick_pg() {
    use crate::db::projects::runs;
    use crate::services::project_engine::Engine;
    let world = world::World::with(|source| {
        source["projects"]["paused_build_nodes"] = json!(["here"]);
        source["workspaces"]["lab"]["pause_safe_tools"] = json!(["write"]);
    })
    .await;
    world.shaped("code", world::headless(), |body| {
        body["project"]["max_active_items"] = json!(1);
        body["pipeline"]["stages"] = json!([
            {"id":"design","name":"설계","run":world::headless(),"outputs":{"doc":"data"},"optional":true},
            {"id":"make","name":"구현","needs":["design"],"run":{"tool":"ship"},"outputs":{"doc":"data"}},
            {"id":"package","name":"등록 도구","needs":["design"],"run":{"tool":"land"},"outputs":{"main":"data"}}
        ]);
    }).await;
    let pool = &world.site.pool;
    let config = &world.site.config;
    let engine = Engine {
        agent_ports: crate::server::worker_registry::project_agent_ports(),
        close_decision: crate::services::chat::decisions::project::conclude,
        post_goal: crate::services::chat::decisions::project::POST_GOAL,
        pool: pool.clone(),
        node: world.node.to_owned(),
        bots: None,
    };
    let mine = async |id: &str| {
        let item = world.site.get(&format!("/projects/code/items/{id}")).await["item"].take();
        world.runs(&item).await
    };
    let add = async |id: &str| {
        let item = json!({"id":id,"title":"초안","priority":"1","level":"high",
            "acceptance":[{"id":"done","text":"된다"}]});
        world.site.done("POST", "/projects/code/items", item).await;
    };
    add("first").await;
    engine.tick(config).await.unwrap();
    let design = mine("first").await[0]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let taken = runs::consume(
        pool,
        &config.workspaces,
        &config.projects.resources,
        design,
        world.node,
    )
    .await
    .unwrap()
    .remove(0);
    let token = taken.evidence["token"].as_str();
    runs::submit(
        pool,
        &config.workspaces,
        design,
        runs::Submission::Token(token),
        &json!({"status":"ok","outputs":{"doc":{"text":"초안"}}}),
        "fixture",
        (
            crate::services::git::worktree_resolver::clean_review,
            async |_, _| None,
        ),
    )
    .await
    .unwrap();

    add("second").await;
    engine.tick(config).await.unwrap();
    let first = mine("first").await;
    let parked = first.iter().find(|run| run["stage_id"] == "make").unwrap();
    assert_eq!(parked["state"], "reserved");
    assert!(
        first
            .iter()
            .any(|run| run["stage_id"] == "package" && run["state"] == "reserved")
    );
    assert!(
        parked["node_id"].is_null()
            && parked["check_after"].is_null()
            && parked["resource_held"] == false
    );
    assert!(
        mine("second")
            .await
            .iter()
            .any(|run| run["stage_id"] == "design" && run["state"] == "reserved")
    );
    world
        .sql(
            "UPDATE stage_runs SET reserved_at=NOW()-INTERVAL '11 minutes' WHERE id=$1",
            parked,
        )
        .await;
    engine.tick(config).await.unwrap();
    let item = world.site.get("/projects/code/items/first").await["item"].clone();
    let waits = item["status_reason"]["waiting"].as_array().unwrap();
    assert!(waits.iter().any(|by| by["reason"] == "paused_build_nodes"));
    assert!(!waits.iter().any(|by| by["reason"] == "no_node"));
    world.channels(json!({"antigravity":"4444"})).await;
    world.shaped("observe-agy", json!({"agent":"lab-agent","provider":"antigravity"}), |body| {
        body["pipeline"]["stages"] = json!([{
            "id":"observe","name":"읽기 전용 확인","run":{"agent":"writer","brief":"확인한다"},"outputs":{"doc":"data"}
        }]);
    }).await;
    world.add("observe-agy", "observe", "초안").await;
    engine.tick(config).await.unwrap();
    let observation = world.site.get("/projects/observe-agy/items/observe").await["item"].clone();
    assert_eq!(
        world.runs(&observation).await[0]["executor"]["provider"],
        "antigravity"
    );
    world.site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn merge_starts_while_review_uses_the_only_project_seat_pg() {
    let world = world::World::open().await;
    world
        .shaped("code", world::thread(), |body| {
            body["project"]["max_active_items"] = json!(1);
            body["pipeline"]["stages"] = json!([
                {"id": "review", "name": "리뷰", "optional": true,
                 "run": {"agent": "writer", "brief": "검토한다"}, "outputs": {"doc": "data"}},
                {"id": "merge", "name": "합치기", "needs": ["review"],
                 "run": {"tool": "land"}, "outputs": {"main": "data"}},
            ]);
        })
        .await;
    let config = &world.site.config;
    let engine = tick_engine(&world, Some(world.bots()));
    world.add("code", "first", "검토 중").await;
    engine.tick(config).await.unwrap();
    engine.tick(config).await.unwrap();
    assert_eq!(
        item_runs(&world, "code", "first").await[0]["state"],
        "started"
    );
    let ship = json!({"id":"ship", "title":"합치기", "priority":"1", "skip":["review"],
        "acceptance":[{"id":"done","text":"합친다"}]});
    world.answers("land-ship", &json!({"status":"ok", "outputs":{"main":1}}));
    world.site.done("POST", "/projects/code/items", ship).await;
    engine.tick(config).await.unwrap();
    for call in world.runner().round(config).await.unwrap().1 {
        call.await.unwrap();
    }
    assert_eq!(world.calls("land-ship").len(), 1);
    assert_eq!(
        item_runs(&world, "code", "first").await[0]["state"],
        "started"
    );
    world.site.close().await;
}

#[cfg(unix)]
async fn item_runs(world: &world::World, project: &str, id: &str) -> Vec<Value> {
    let path = format!("/projects/{project}/items/{id}");
    world.runs(&world.site.get(&path).await["item"]).await
}

#[cfg(unix)]
fn tick_engine(
    world: &world::World,
    bots: Option<Arc<dyn crate::services::routines::discord_port::RoutineBotHttpPort>>,
) -> crate::services::project_engine::Engine {
    crate::services::project_engine::Engine {
        agent_ports: crate::server::worker_registry::project_agent_ports(),
        close_decision: crate::services::chat::decisions::project::conclude,
        post_goal: crate::services::chat::decisions::project::POST_GOAL,
        pool: world.site.pool.clone(),
        node: world.node.to_owned(),
        bots,
    }
}

#[cfg(unix)]
async fn item_lines(world: &world::World) -> Vec<String> {
    let mut config = (*world.site.config).clone();
    config.cluster.api_base_url = Some("https://desk.example.com".into());
    for _ in 0..3 {
        tick_engine(world, Some(world.bots()))
            .tick(&config)
            .await
            .unwrap();
    }
    let rows: Vec<(String, String, Option<Value>)> = sqlx::query_as(
        "SELECT target || ' ' || bot, content, session_notice FROM message_outbox
         WHERE reason_code IN ('project_item', 'project_merges') ORDER BY id",
    )
    .fetch_all(&world.site.pool)
    .await
    .unwrap();
    assert!(
        rows.iter()
            .all(|(target, ..)| target == "channel:4242 claude"),
        "{rows:?}"
    );
    let line = |(_, content, card): (String, String, Option<Value>)| {
        let card = card.expect("every project notice is a card");
        for part in ["title", "project", "reason"] {
            assert!(content.contains(card[part].as_str().unwrap_or_default()));
        }
        assert!(
            !content.contains("http") && !content.contains("<#"),
            "{content}"
        );
        let links = card["links"].as_array().unwrap();
        assert!(links.len() <= 1, "{card}");
        let button = links.first().map(|link| link[0].as_str().unwrap());
        let body = card["body"].as_str().unwrap_or_default();
        let order = ["결정 보기", "PR 보기", "작업 대화 보기", "일감 보기"];
        let first = order
            .into_iter()
            .find(|label| button == Some(*label) || body.contains(*label));
        assert_eq!(button, first, "{card}");
        if let Some(label) = button {
            assert!(!body.contains(label), "{card}");
        }
        match card["kind"].as_str().unwrap() {
            "merges" => assert!(card["items"][0]["url"].is_string(), "{card}"),
            "stalled" => {
                assert_eq!(button, Some("작업 대화 보기"), "{card}");
                assert_eq!(
                    body,
                    "[일감 보기](<https://desk.example.com/projects?id=code&item=old>)"
                );
            }
            "returned" => assert_eq!(button, Some("작업 대화 보기"), "{card}"),
            _ => {}
        }
        content
    };
    rows.into_iter().map(line).collect()
}

#[cfg(unix)]
fn observes(body: &mut Value) {
    body["pipeline"]["stages"]
        .as_array_mut()
        .unwrap()
        .truncate(1);
}

#[cfg(unix)]
#[tokio::test]
async fn a_capped_thread_reservation_leaves_its_slot_to_the_next_project_pg() {
    let world = world::World::open().await;
    let mut config = (*world.site.config).clone();
    config.projects.max_agent_runs = 2;
    world.shaped("code", world::thread(), observes).await;
    let live = tick_engine(&world, Some(world.bots()));
    world.add("code", "first", "초안").await;
    live.tick(&config).await.unwrap();
    live.tick(&config).await.unwrap();
    world.add("code", "second", "초안").await;
    live.tick(&config).await.unwrap();
    let limit = json!({"expected_revision": 1, "max_active_items": 1});
    world.site.done("PATCH", "/projects/code", limit).await;
    world.shaped("probe", world::thread(), observes).await;
    world.add("probe", "p1", "초안").await;
    live.tick(&config).await.unwrap();
    assert_eq!(
        item_runs(&world, "probe", "p1").await[0]["state"],
        "reserved"
    );
    let aged = "UPDATE stage_runs SET reserved_at=NOW()-INTERVAL '11 minutes' WHERE id=$1";
    let second = item_runs(&world, "code", "second").await;
    world.sql(aged, &second[0]).await;
    live.tick(&config).await.unwrap();
    live.tick(&config).await.unwrap();
    let second = item_runs(&world, "code", "second").await;
    assert_eq!(second[0]["state"], "reserved");
    assert_ne!(second[0]["evidence"]["idle"], true);
    assert_eq!(
        item_runs(&world, "probe", "p1").await[0]["state"],
        "started"
    );
    world.site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn rules_turned_on_mid_run_still_collect_started_runs_pg() {
    let world = world::World::open().await;
    let server = world.serve(world::SOON);
    let reached = |stage: &'static str, field: &'static str, value: &'static str| {
        move |runs: &Value| {
            let mut runs = runs.as_array().unwrap().iter();
            runs.any(|run| {
                let seen = run["stage_id"] == stage && run[field] == value;
                seen && (value != "started" || !run["check_after"].is_null())
            })
        }
    };
    world
        .shaped("code", world::headless(), world::commits)
        .await;
    world.answers("write-ship", &world::built());
    world.answers("land-ship", &world::pending(json!("merging")));
    world.answers("write-live", &world::pending(json!({"session": "live"})));
    let path = "/projects/code/items";
    world.site.done("POST", path, measured("ship")).await;
    let landing = reached("land", "state", "started");
    world.until("/project-runs", "runs", landing).await;
    world.add("code", "live", "초안").await;
    let building = reached("make", "state", "started");
    world.until("/project-runs", "runs", building).await;

    let mut config = ruled(&world);
    config.projects.paused_build_nodes.insert("here".to_owned());
    crate::config_live_reload::install(config);
    world.lift("land-ship.answer");
    world.answers("write-live", &world::built());
    let landed = reached("land", "outcome", "passed");
    world.until("/project-runs", "runs", landed).await;
    let made = |runs: &Value| {
        let runs = runs.as_array().unwrap().iter();
        let made = runs.filter(|run| run["stage_id"] == "make" && run["outcome"] == "passed");
        made.count() == 2
    };
    world.until("/project-runs", "runs", made).await;
    world.close(server).await;
}

#[cfg(unix)]
fn measured(id: &str) -> Value {
    json!({
        "id": id, "title": "초안", "priority": "1",
        "acceptance": [{"id": "done", "text": "된다"}],
        "input": {"landing_metrics": ["latency_ms"]}})
}

#[cfg(unix)]
fn ruled(world: &world::World) -> Config {
    let mut config = (*world.site.config).clone();
    let rules = json!({"tools": ["land"], "verifier": "check", "input": "make.doc"});
    let lab = config.workspaces.get_mut("lab").unwrap();
    lab.landing_rules = serde_json::from_value(rules).unwrap();
    config
}

#[cfg(unix)]
#[tokio::test]
async fn landings_begun_before_the_rules_survive_a_lost_node_and_a_restart_pg() {
    let mut world = world::World::open().await;
    let seen = "INSERT INTO worker_nodes (instance_id, last_heartbeat_at) VALUES ('there', NOW())
                ON CONFLICT (instance_id) DO UPDATE SET last_heartbeat_at = NOW()";
    let gone = "UPDATE worker_nodes SET last_heartbeat_at = NOW() - INTERVAL '1 hour'";
    let pool = world.site.pool.clone();
    sqlx::query(seen).execute(&pool).await.unwrap();
    world.answers("land-polled", &world::pending(json!("merging")));
    world.flag("land-called.hold");
    world.project("code", world::headless()).await;
    for id in ["polled", "called"] {
        let path = "/projects/code/items";
        world.site.done("POST", path, measured(id)).await;
    }
    world.node = "there";
    let lost = world.serve(world::SOON);
    world.called("land-called", 1).await;
    let polled = |runs: &Value| {
        let mut runs = runs.as_array().unwrap().iter();
        runs.any(|run| run["stage_id"] == "land" && run["state"] == "started")
    };
    world.until("/project-runs", "runs", polled).await;
    drop(lost);
    sqlx::query(gone).execute(&pool).await.unwrap();

    crate::config_live_reload::install(ruled(&world));
    world.node = "here";
    let other = world.serve(world::SOON);
    let doubted = |runs: &Value| {
        let runs = runs.as_array().unwrap().iter();
        runs.filter(|run| run["state"] == "unknown").count() == 2
    };
    world.until("/project-runs", "runs", doubted).await;
    drop(other);

    world.lift("land-polled.answer");
    world.lift("land-called.hold");
    sqlx::query(seen).execute(&pool).await.unwrap();
    world.node = "there";
    let back = world.serve(world::SOON);
    for id in ["polled", "called"] {
        assert_eq!(world.steps("code", id).await, world::PASSED);
    }
    world.close(back).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_landing_that_never_started_still_obeys_the_pause_and_the_rules_pg() {
    let world = world::World::open().await;
    let server = world.serve(world::SOON);
    let deferred = json!({"status": "pending", "started": false, "check_after_s": 3_600});
    world.answers("land-wait", &deferred);
    world.project("code", world::headless()).await;
    let path = "/projects/code/items";
    world.site.done("POST", path, measured("wait")).await;
    let landing = "/project-runs?stage=land";
    let waits = |runs: &Value| !runs[0]["check_after"].is_null();
    let runs = world.until(landing, "runs", waits).await;

    let mut config = (*world.site.config).clone();
    config.projects.paused_build_nodes.insert("here".to_owned());
    let lab = config.workspaces.get_mut("lab").unwrap();
    lab.pause_safe_tools = ["check", "write"].map(str::to_owned).into();
    crate::config_live_reload::install(config);
    let checked = |body: &mut Value| {
        let stages = body["pipeline"]["stages"].as_array_mut();
        stages.unwrap().truncate(2);
    };
    world.shaped("probe", world::headless(), checked).await;
    world.add("probe", "probe", "초안").await;
    let steps = world.steps("probe", "probe").await;
    assert_eq!(steps, ["make passed", "check passed"]);

    world.lift("land-wait.answer");
    let due = "UPDATE stage_runs SET check_after = NOW() WHERE id = $1";
    world.sql(due, &runs[0]).await;
    world.add("probe", "again", "초안").await;
    let steps = world.steps("probe", "again").await;
    assert_eq!(steps, ["make passed", "check passed"]);
    world.called("land-wait", 1).await;

    crate::config_live_reload::install(ruled(&world));
    let refused = |runs: &Value| runs[0]["outcome"] == "errored";
    world.until(landing, "runs", refused).await;
    world.called("land-wait", 1).await;
    world.close(server).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_finished_project_is_recorded_once_even_after_a_restart_pg() {
    let world = world::World::open().await;
    world.flag("land-two.hold");
    let server = world.serve(world::SOON);
    world.project("code", world::headless()).await;
    for (id, title) in [("one", "첫 준비"), ("two", "A 완료 일감")] {
        world.add("code", id, title).await;
    }
    world.steps("code", "one").await;
    world.called("land-two", 1).await;
    world.lift("land-two.hold");
    world.steps("code", "two").await;
    world.finished(&["code"]).await;
    drop(server);
    let server = world.serve(world::SOON);
    world.add("code", "again", "B 완료 일감").await;
    world.steps("code", "again").await;
    world.finished(&["code", "code"]).await;
    world.project("followup", world::headless()).await;
    world.add("followup", "three", "초안").await;
    world.steps("followup", "three").await;
    world.finished(&["code", "code", "followup"]).await;
    let told: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(&world.site.pool)
        .await
        .unwrap();
    assert_eq!(told, 0, "a finish leaves the user nothing to do");
    world.close(server).await;
}

#[tokio::test]
async fn a_project_is_saved_only_with_a_sound_pipeline_and_a_place_to_ask_pg() {
    let site = Site::open().await;
    let project = json!({"id": "doc", "workspace_id": "lab", "name": "문서", "status": "active"});
    let body = json!({"project": project, "pipeline": pipeline("checked")});
    let bare = Body::from(body.to_string());
    let reply = site.raw(Method::POST, "/projects", false, bare).await;
    reply.refused(403, "actor_required");
    let mut broken = body.clone();
    broken["pipeline"]["stages"][0]["run"]["tool"] = json!("nothing");
    let refused = site.send("POST", "/projects", broken).await;
    let refused = refused.refused(422, "pipeline_invalid");
    assert_eq!(
        refused["context"]["problems"][0]["at"],
        "stages.make.run.tool"
    );
    for agent in ["mute", "nobody"] {
        let mut lost = body.clone();
        lost["project"]["decision_agent"] = json!(agent);
        let refused = site.send("POST", "/projects", lost).await;
        refused.refused(422, "decision_target_missing");
    }
    let made = site.done("POST", "/projects", body.clone()).await;
    assert_eq!(made["project"]["pipeline_revision"], 1);
    site.send("POST", "/projects", body)
        .await
        .refused(409, "project_exists");
    let copy = json!({"id": "copy", "workspace_id": "lab", "name": "복사"});
    let copy = json!({"project": copy, "pipeline_from": "doc"});
    site.done("POST", "/projects", copy).await;
    let copied = site.get("/projects/copy/pipeline").await;
    assert_eq!(copied["pipeline"]["definition"], pipeline("checked"));
    let cap = json!({"expected_revision": 1, "paid_cap_usd": 100});
    site.send("PATCH", "/projects/doc", cap)
        .await
        .refused(422, "invalid_body");
    let name = json!({"expected_revision": 1, "name": "새 이름"});
    let renamed = site.done("PATCH", "/projects/doc", name.clone()).await;
    assert_eq!(renamed["project"]["name"], "새 이름");
    site.send("PATCH", "/projects/doc", name)
        .await
        .refused(409, "project_revision_conflict");
    let mut save = json!({
        "definition": pipeline("batched"), "expected_revision": 1, "reason": "교체", "dry_run": true});
    let path = "/projects/doc/pipeline";
    assert_eq!(site.done("PUT", path, save.clone()).await["revision"], 1);
    save["dry_run"] = json!(false);
    assert_eq!(site.done("PUT", path, save.clone()).await["revision"], 2);
    site.send("PUT", path, save)
        .await
        .refused(409, "pipeline_revision_conflict");
    let revisions = site.get("/projects/doc/pipeline/revisions").await;
    assert_eq!(revisions["revisions"].as_array().unwrap().len(), 2);
    let first = site.get("/projects/doc/pipeline/revisions/1").await;
    assert_eq!(first["pipeline"]["definition"], pipeline("checked"));
    let tools = serde_json::to_value(&site.config.workspaces["lab"].tools).unwrap();
    assert_eq!(tools["paint"]["paid"]["usd"], 2.0);
    assert_eq!(tools["paint"]["params"], json!({}));
    assert_eq!(tools["film"]["params"]["sound"], json!([true, false]));
    assert_eq!(site.get("/workspaces").await["workspaces"][0]["id"], "lab");
    site.close().await;
}

#[tokio::test]
async fn a_pipeline_preview_and_a_save_pass_the_same_revision_check_pg() {
    let site = Site::open().await;
    let project = json!({"id": "doc", "workspace_id": "lab", "name": "문서", "status": "active"});
    let body = json!({"project": project, "pipeline": pipeline("checked")});
    site.done("POST", "/projects", body).await;
    let path = "/projects/doc/pipeline";
    let save = |revision, dry_run| {
        json!({
            "definition": pipeline("batched"), "expected_revision": revision, "reason": "교체",
            "dry_run": dry_run,
        })
    };
    sqlx::query("INSERT INTO project_items (uid, project_id, id, title, status, pipeline_revision_id, eval)
        SELECT gen_random_uuid(), 'doc', s, s, s, CASE WHEN s IN ('running','done') THEN r.id END,
               CASE WHEN s = 'draft' THEN '{}'::jsonb END
        FROM project_pipeline_revisions r CROSS JOIN unnest(ARRAY['running','ready','cancelled','done','draft']) s
        WHERE r.project_id = 'doc'")
        .execute(&site.pool).await.unwrap();
    for field in ["state", "status", "evidence", "runs"] {
        for nested in [false, true] {
            let mut made = save(1, false);
            if nested {
                made["definition"][field] = json!("passed");
            } else {
                made[field] = json!("passed");
            }
            assert!(
                site.send("PUT", path, made).await.status.is_client_error(),
                "{field} / {nested}"
            );
        }
    }
    let preview = site.done("PUT", path, save(1, true)).await;
    let impact = json!({"dry_run": true, "revision": 1, "new_definition_items": 1, "old_definition_items": 1});
    assert_eq!(preview, impact);
    let history = site.get("/projects/doc/pipeline/revisions").await;
    assert_eq!(history["revisions"].as_array().unwrap().len(), 1);
    site.send("PUT", path, save(0, true))
        .await
        .refused(409, "pipeline_revision_conflict");
    let (one, two) = tokio::join!(
        site.send("PUT", path, save(1, false)),
        site.send("PUT", path, save(1, false))
    );
    let (won, lost) = match one.status {
        StatusCode::OK => (one, two),
        _ => (two, one),
    };
    assert_eq!(
        won.json(),
        json!({"dry_run":false,"revision":2,"new_definition_items":1,"old_definition_items":1})
    );
    let lost = lost.refused(409, "pipeline_revision_conflict");
    let current = json!({
        "reason": "pipeline_revision_conflict", "expected_revision": 1, "current_revision": 2,
        "current_actor": "lab-agent",
    });
    assert_eq!(lost["context"], current);
    sqlx::query("UPDATE projects SET control = 'stopping'")
        .execute(&site.pool)
        .await
        .unwrap();
    site.send("PUT", path, save(2, true))
        .await
        .refused(409, "project_stopping");
    let revisions = site.get("/projects/doc/pipeline/revisions").await;
    assert_eq!(revisions["revisions"].as_array().unwrap().len(), 2);
    site.close().await;
}

#[tokio::test]
async fn an_artifact_comes_back_from_the_node_that_holds_it_pg() {
    let mut site = Site::open().await;
    let put = "/project-artifacts?name=a.html";
    let stored = site.raw(Method::PUT, put, true, Body::from("bytes")).await;
    let stored = stored.json();
    let hash = "sha256:277089d91c0bdf4f2e6862ba7e4a07605119431f5d13f726dd352b06f1b206a9";
    assert_eq!(stored["artifact"]["hash"], hash);
    let path = format!("/project-artifacts/{hash}");
    let found = site.raw(Method::GET, &path, false, Body::empty()).await;
    assert_eq!(found.bytes, b"bytes");
    assert_eq!(found.headers[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(found.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let mut state = site.state.clone();
    state.cluster_instance_id = Some("there".into());
    let there = domains::runtime::project_runs(state.clone()).with_state(state);
    let here = std::mem::replace(&mut site.app, there);
    let moved = site.raw(Method::PUT, put, true, Body::from("bytes")).await;
    assert_eq!(moved.json()["artifact"]["node_id"], "there");
    site.app = here;
    let lost = site.raw(Method::GET, &path, false, Body::empty()).await;
    lost.refused(409, "artifact_node_unknown");
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, capabilities)
         VALUES ('there', '{\"agentdesk_api\": {\"base_url\": \"http://192.0.2.7:8791\"}}')",
    )
    .execute(&site.pool)
    .await
    .unwrap();
    let sent = site.raw(Method::GET, &path, false, Body::empty()).await;
    assert_eq!(sent.status, StatusCode::TEMPORARY_REDIRECT);
    let there = format!("http://192.0.2.7:8791/api{path}");
    assert_eq!(sent.headers[header::LOCATION], there);
    let missing = site
        .raw(Method::GET, "/project-artifacts/x", false, Body::empty())
        .await;
    missing.refused(404, "artifact_not_found");
    site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_item_done_by_a_lane_waits_until_it_is_repinned_to_threads_pg() {
    let mut world = world::World::open().await;
    let server = world.serve(world::SOON);
    world.project("code", world::thread()).await;
    world.pass("code", "old").await;
    let lane = json!({"type": "agent", "lane": "lane_mac", "provider": "codex"});
    let stored = [
        "UPDATE stage_runs SET executor = $1 WHERE stage_id = 'make'",
        "UPDATE project_pipeline_revisions
         SET definition = jsonb_set(definition, '{roles,writer}', jsonb_build_array($1 - 'type'))",
    ];
    for stored in stored {
        let stored = sqlx::query(stored).bind(&lane);
        stored.execute(&world.site.pool).await.unwrap();
    }
    let item = "/projects/code/items/old";
    let redo = json!({"action": "redo", "stage": "make", "key": "", "reason": "다시"});
    let again = format!("{item}/actions");
    world.site.done("POST", &again, redo).await;
    let waiting = world.waits("code", "old", "no_candidate").await;
    assert_eq!(
        world.runs(&waiting).await[0]["executor"]["lane"],
        "lane_mac"
    );
    assert!(world.quiet());

    let path = "/projects/code/pipeline";
    let mut shown = world.site.get(path).await;
    let offered = shown["options"]["roles"][0]["models"][0]["by"].take();
    assert_eq!(offered, world::thread());
    let mut changed = shown["pipeline"]["definition"].take();
    changed["pipeline"] = json!("threads");
    let mut save = json!({"definition": changed, "expected_revision": 1, "reason": "교체"});
    let refused = world.site.send("PUT", path, save.clone()).await;
    refused.refused(422, "pipeline_invalid");
    save["definition"]["roles"]["writer"] = json!([offered]);
    world.site.done("PUT", path, save).await;
    let why = json!({"reason": "스레드로 잇는다"});
    world.site.done("POST", &format!("{item}/repin"), why).await;
    let turn = world.turn().await;
    world.write(&turn).await;
    world.status("code", "old", "done").await;
    world.close(server).await;
}

#[tokio::test]
async fn only_old_files_that_nothing_points_at_are_removed_pg() {
    let root = crate::config::runtime_root().unwrap();
    let site = Site::open().await;
    let mut files = pipeline("batched");
    files["stages"][0]["outputs"] = json!({"pr": "file"});
    let project = json!({"id": "doc", "workspace_id": "lab", "name": "문서", "status": "active"});
    let body = json!({"project": project, "pipeline": files});
    site.done("POST", "/projects", body).await;
    let mut kept = Vec::new();
    for name in ["made", "given", "pinned", "loose", "fresh"] {
        let path = format!("/project-artifacts?name={name}");
        let stored = site.raw(Method::PUT, &path, true, Body::from(name)).await;
        let hash = stored.json()["artifact"]["hash"].take();
        let file = hash.as_str().unwrap().trim_start_matches("sha256:");
        kept.push((hash.clone(), root.join("artifacts").join(file)));
    }
    let item = json!({
        "id": "fix", "title": "고침", "priority": "1", "input": {"picture": kept[2].0},
        "acceptance": [{"id": "done", "text": "된다"}]});
    site.done("POST", "/projects/doc/items", item).await;
    let run = site.start("/projects/doc/items/fix", "land").await.unwrap();
    let revision = site.get("/projects/doc/items/fix").await["item"]["revision"].take();
    let changed = json!({"expected_revision": revision, "input": {"picture": kept[1].0}});
    site.done("PATCH", "/projects/doc/items/fix", changed).await;
    let report = json!({"status": "ok", "outputs": {"pr": kept[0].0}});
    site.settle(&run["id"], report).await;
    let logs = root.join("project-runs");
    std::fs::create_dir_all(&logs).unwrap();
    let logs = ["old.log", "new.log"].map(|name| logs.join(name));
    for log in &logs {
        std::fs::write(log, "").unwrap();
    }
    let old = SystemTime::now() - Duration::from_secs(15 * 86_400);
    let files = kept.iter().map(|(_, file)| file);
    for file in files.clone().take(4).chain(&logs[..1]) {
        let file = File::options().write(true).open(file).unwrap();
        file.set_modified(old).unwrap();
    }
    sqlx::query(
        "UPDATE artifacts SET created_at = NOW() - INTERVAL '15 days' WHERE name <> 'fresh'",
    )
    .execute(&site.pool)
    .await
    .unwrap();
    sweep(site.pool.clone()).await.unwrap();
    let known: Vec<String> = sqlx::query_scalar("SELECT name FROM artifacts ORDER BY name")
        .fetch_all(&site.pool)
        .await
        .unwrap();
    assert_eq!(known, ["fresh", "given", "made", "pinned"]);
    let left: Vec<_> = files.chain(&logs).map(|file| file.exists()).collect();
    assert_eq!(left, [true, true, true, false, true, false, true]);
    site.close().await;
}

fn ok(outputs: Value) -> Value {
    json!({"status": "ok", "outputs": outputs})
}

fn split_pipeline() -> Value {
    json!({"pipeline": "split", "release_after": "land", "stages": [
        {"id": "design", "name": "설계", "optional": true, "run": {"tool": "write"},
         "outputs": {"doc": "file", "items": "data"}},
        {"id": "design_review", "name": "설계 리뷰", "judges": "design", "run": {"tool": "check"},
         "pass": [{"measure": "score", "op": ">=", "value": 5}]},
        {"id": "implement", "name": "구현", "optional": true, "needs": ["design"],
         "run": {"tool": "write"}, "outputs": {"commit": "data"}},
        {"id": "land", "name": "머지", "optional": true, "needs": ["implement"],
         "run": {"tool": "merge"}, "outputs": {"main": "data"}},
        {"id": "deploy", "name": "배포", "optional": true, "needs": ["land"],
         "run": {"tool": "write"}, "outputs": {"rollout": "data"}},
        {"id": "close", "name": "이슈 닫기", "needs": ["deploy"],
         "run": {"tool": "join"}, "outputs": {"done": "data"}}]})
}

fn two_items() -> Value {
    json!([
        {"id": "store", "title": "목록을 저장한다", "body": "할 일과 시험", "level": "중",
         "acceptance": [{"id": "dod-1", "text": "재시작해도 목록이 남는다"}],
         "input": {"target_files": ["src/a.rs", "src/b.rs"], "new_files": ["src/b.rs"]}},
        {"id": "show", "title": "목록을 보여 준다", "body": "할 일과 시험",
         "acceptance": [{"id": "dod-2", "text": "화면에 목록이 보인다"}],
         "input": {"target_files": ["src/c.rs"]},
         "depends_on": ["store"], "required_results": {"store": "목록을 읽는 함수"}}])
}

fn design(items: Value) -> Value {
    ok(json!({"doc": format!("sha256:{}", "a".repeat(64)), "items": items}))
}

async fn split_site() -> Site {
    let site = Site::open().await;
    let project = json!({"id": "code", "workspace_id": "lab", "name": "code", "status": "active"});
    let body = json!({"project": project, "pipeline": split_pipeline()});
    site.done("POST", "/projects", body).await;
    let item = json!({"id": "big", "title": "큰 이슈", "body": "큰 일", "priority": "1",
        "repo": "owner/repo", "issue_number": 7, "closes_issue": true,
        "acceptance": [{"id": "dod-1", "text": "재시작해도 목록이 남는다"},
                       {"id": "dod-2", "text": "화면에 목록이 보인다"}]});
    site.done("POST", "/projects/code/items", item).await;
    site
}

impl Site {
    async fn plan(&self, id: &str) {
        use crate::db::projects::runs;
        let uid = self.item(id).await["uid"].take();
        let uid = uid.as_str().unwrap().parse().unwrap();
        let seat = runs::Seat {
            seat: true,
            load: &|_, _, _| Ok(0),
            ..runs::NO_SEAT
        };
        runs::plan(&self.pool, &self.config.workspaces, uid, seat, "server")
            .await
            .unwrap();
    }

    async fn offer(&self, items: Value) -> Reply {
        let run = self.start("/projects/code/items/big", "design").await;
        let path = format!(
            "/project-runs/{}/result",
            run.unwrap()["id"].as_str().unwrap()
        );
        let body = json!({"token": "held", "report": design(items)});
        self.send("POST", &path, body).await
    }

    async fn split(&self, items: Value) {
        let taken = self.offer(items).await;
        assert!(taken.status.is_success(), "{}", taken.json());
        let good = json!({"status": "ok", "measures": {"score": 9}});
        self.finish("big", "design_review", good).await;
        self.plan("big").await;
    }

    async fn build(&self, id: &str) {
        self.finish(id, "implement", ok(json!({"commit": 1}))).await;
        self.finish(id, "land", ok(json!({"main": 1}))).await;
        self.finish(id, "deploy", ok(json!({"rollout": 1}))).await;
        self.finish(id, "close", ok(json!({"done": 1}))).await;
    }

    async fn ids(&self) -> Vec<String> {
        let items = self.get("/projects/code/items").await["items"].take();
        let ids = items.as_array().unwrap().iter();
        let mut ids: Vec<_> = ids
            .map(|by| by["id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
    }
}

#[tokio::test]
async fn a_design_list_becomes_ordered_items_and_the_parent_closes_last_pg() {
    let site = split_site().await;
    let after = json!({"id": "after", "title": "다음 일", "priority": "1", "depends_on": ["big"],
        "required_results": {"big": "목록"},
        "acceptance": [{"id": "done", "text": "된다"}]});
    site.done("POST", "/projects/code/items", after).await;
    let taken = site.offer(two_items()).await;
    assert!(taken.status.is_success(), "{}", taken.json());
    site.plan("big").await;
    assert_eq!(site.ids().await, ["after", "big"]);
    let good = json!({"status": "ok", "measures": {"score": 9}});
    site.finish("big", "design_review", good).await;
    assert_eq!(site.ids().await, ["after", "big"]);
    site.plan("big").await;
    assert_eq!(site.ids().await, ["after", "big", "big-show", "big-store"]);

    let written = two_items();
    for (id, written, needs) in [
        ("big-store", &written[0], json!([])),
        ("big-show", &written[1], json!(["big-store"])),
    ] {
        let item = site.item(id).await;
        for field in ["title", "acceptance", "input", "level"] {
            assert_eq!(item[field], written[field], "{id} {field}");
        }
        assert_eq!(item["depends_on"], needs);
        assert_eq!(item["repo"], "owner/repo");
        assert_eq!(item["issue_number"], 7);
        assert_eq!(item["closes_issue"], false);
        assert_eq!(item["priority"], "1");
        assert_eq!(item["skip"], json!(["design"]));
        let body = item["body"].as_str().unwrap();
        let last = body.lines().last().unwrap();
        assert!(body.starts_with("할 일과 시험"), "{body}");
        assert!(
            last.contains("big") && last.contains(&"a".repeat(64)),
            "{last}"
        );
    }
    let parent = site.item("big").await;
    assert_eq!(parent["depends_on"], json!(["big-show", "big-store"]));
    let children = parent["children"].as_array().unwrap();
    let seen: Vec<_> = children
        .iter()
        .map(|by| (by["id"].as_str().unwrap(), by["status"].as_str().unwrap()))
        .collect();
    assert_eq!(seen, [("big-store", "ready"), ("big-show", "waiting")]);

    let store = "big-store";
    site.finish(store, "implement", ok(json!({"commit": 1})))
        .await;
    site.finish(store, "land", ok(json!({"main": 1}))).await;
    assert_eq!(site.item("big-show").await["status"], "ready");
    assert_eq!(site.start("/projects/code/items/big", "close").await, None);
    let parent = site.item("big").await;
    assert_eq!(parent["status"], "running");
    assert_eq!(parent["released_at"], Value::Null);
    assert_eq!(site.item("after").await["status"], "waiting");
    site.finish(store, "deploy", ok(json!({"rollout": 1})))
        .await;
    site.finish(store, "close", ok(json!({"done": 1}))).await;
    site.build("big-show").await;

    site.finish("big", "close", ok(json!({"done": 1}))).await;
    site.plan("big").await;
    let parent = site.item("big").await;
    assert_eq!(parent["status"], "done");
    assert!(parent["released_at"].is_string());
    assert_eq!(site.item("after").await["status"], "ready");
    let runs = site.get("/project-runs").await["runs"].take();
    let runs = runs.as_array().unwrap().iter();
    let mine = runs.filter(|run| run["item_uid"] == parent["uid"]);
    let mut mine: Vec<_> = mine.map(|run| run["stage_id"].as_str().unwrap()).collect();
    mine.sort();
    assert_eq!(mine, ["close", "design", "design_review"]);
    site.close().await;
}

#[tokio::test]
async fn a_person_approves_the_split_before_any_item_exists_pg() {
    use crate::db::projects::runs;
    let site = split_site().await;
    let mut definition = split_pipeline();
    definition["stages"].as_array_mut().unwrap().insert(2, json!(
        {"id": "approve_split", "name": "나누기 승인", "judges": "design", "needs": ["design_review"],
         "run": {"decision": {"ask": "이렇게 나눠 시작할까요?", "options": [
             {"key": "yes", "label": "시작", "result": "pass"},
             {"key": "no", "label": "다시 나누기", "result": "fail"}]}}}));
    let save = json!({"definition": definition, "expected_revision": 1, "reason": "승인"});
    site.done("PUT", "/projects/code/pipeline", save).await;
    for (choice, kept) in [
        ("no", &["big"][..]),
        ("yes", &["big", "big-show", "big-store"]),
    ] {
        let mut items = two_items();
        items[0]["title"] = json!(choice);
        site.split(items).await;
        assert_eq!(site.ids().await, ["big"]);
        site.start("/projects/code/items/big", "approve_split")
            .await;
        let runs = site.get("/project-runs").await["runs"].take();
        let mut runs = runs.as_array().unwrap().iter();
        let asked = runs
            .find(|run| run["stage_id"] == "approve_split" && run["state"] != "settled")
            .unwrap();
        let id = asked["id"].as_str().unwrap().parse().unwrap();
        let workspaces = &site.config.workspaces;
        runs::choose(&site.pool, workspaces, id, choice, None, "시험")
            .await
            .unwrap();
        site.plan("big").await;
        assert_eq!(site.ids().await, kept);
    }
    site.close().await;
}

#[tokio::test]
async fn a_wrong_split_list_is_refused_with_every_reason_and_costs_no_round_pg() {
    let site = split_site().await;
    let other = json!({"id": "big-store", "title": "먼저 있던 일", "priority": "1",
        "acceptance": [{"id": "done", "text": "된다"}]});
    let alone = |id: &str, rule: Value| {
        json!({"id": id, "title": id, "body": "", "acceptance": [rule],
               "input": {"target_files": [format!("src/{id}.rs")]}})
    };
    let rule = |id: &str, text: &str| json!({"id": id, "text": text});
    let changed = |change: fn(&mut Value)| {
        let mut items = two_items();
        change(&mut items);
        items
    };
    let many: Vec<_> = (0..11)
        .map(|n| alone(&format!("n{n}"), rule(&format!("own-{n}"), &format!("{n}"))))
        .collect();
    let cases: Vec<(Value, &[&str])> = vec![
        (
            json!({"id": "store"}),
            &["items에는 일감 목록을 배열로 내세요."],
        ),
        (
            changed(|by| {
                by[0]["depends_on"] = json!(["show"]);
                by[0]["required_results"] = json!({"show": "화면"});
            }),
            &["앞선 일감이 서로를 기다려요.", " → "],
        ),
        (
            changed(|by| {
                by[1]["depends_on"] = json!(["nobody"]);
                by[1]["required_results"] = json!({"nobody": "결과"});
            }),
            &["앞선 일감으로 적은 일감이 없어요. (nobody)"],
        ),
        (
            changed(|by| by[0]["id"] = json!("show")),
            &["show 일감이 이미 있어요. 다른 id를 쓰세요."],
        ),
        (
            changed(|by| by[0]["id"] = json!("Not Good")),
            &["ID는 영문 소문자, 숫자, -, _ 1~64자입니다."],
        ),
        (
            changed(|by| by[0]["input"]["target_files"] = json!(["../a.rs"])),
            &["target_files에는 저장소 상대 파일 경로를 적으세요."],
        ),
        (
            changed(|by| by[1]["required_results"] = json!({})),
            &["먼저 받아야 하는 결과를 required_results.store에 적으세요."],
        ),
        (
            json!([two_items()[0]]),
            &[
                "일감은 2~10개로 나누세요. 나눌 필요가 없으면 []를 내세요. 지금은 1개예요.",
                "이슈의 완료 기준 dod-2를 맡은 일감이 없어요.",
            ],
        ),
        (
            json!(many),
            &[
                "지금은 11개예요.",
                "이슈의 완료 기준 dod-1, dod-2를 맡은 일감이 없어요.",
            ],
        ),
        (
            changed(|by| by[1]["acceptance"] = json!([])),
            &["show 일감에 완료 기준이 없어요."],
        ),
        (
            changed(|by| by[1]["input"] = json!({})),
            &["show 일감에 고칠 파일(target_files)이 없어요."],
        ),
        (
            changed(|by| {
                let first = by[0]["acceptance"][0].clone();
                by[1]["acceptance"].as_array_mut().unwrap().push(first);
            }),
            &["완료 기준 dod-1를 store, show가 같이 맡았어요. 하나에만 넣으세요."],
        ),
        (
            changed(|by| {
                for index in 0..2 {
                    let own = json!({"id": format!("own-{index}"), "text": "같은 글"});
                    by[index]["acceptance"].as_array_mut().unwrap().push(own);
                }
            }),
            &["가 같이 맡았어요. 하나에만 넣으세요."],
        ),
        (
            changed(|by| by[0]["acceptance"][0]["text"] = json!("더 쉬운 기준")),
            &["완료 기준 dod-1의 글이 이슈와 달라요. 그대로 옮기세요."],
        ),
        (
            changed(|by| {
                by[0]["repo"] = json!("owner/repo");
                by[1]["skip"] = json!([]);
            }),
            &[
                "store 일감의 repo은 서버가 채워요. 빼 주세요.",
                "show 일감의 skip은 서버가 채워요. 빼 주세요.",
            ],
        ),
    ];
    for (items, reasons) in cases {
        let refused = site.offer(items).await.refused(422, "items_invalid");
        let text = refused["error"].as_str().unwrap();
        for reason in reasons {
            assert!(text.contains(reason), "{reason}: {text}");
        }
        assert_eq!(site.ids().await, ["big"]);
    }
    site.done("POST", "/projects/code/items", other).await;
    let taken = site.offer(two_items()).await.refused(422, "items_invalid");
    let text = taken["error"].as_str().unwrap();
    assert!(text.contains("store 일감이 이미 있어요. 다른 id를 쓰세요."));
    let runs = site.get("/project-runs").await["runs"].take();
    assert_eq!(runs.as_array().unwrap().len(), 1);
    assert_eq!(runs[0]["attempt"], 1);
    assert_ne!(runs[0]["state"], "settled");
    site.close().await;
}

#[tokio::test]
async fn a_failed_split_item_asks_once_while_the_others_go_on_pg() {
    use crate::db::projects::runs;
    let site = split_site().await;
    let mut items = two_items();
    items.as_array_mut().unwrap().push(json!({"id": "solo", "title": "따로 하는 일",
        "acceptance": [{"id": "own", "text": "따로 된다"}], "input": {"target_files": ["src/d.rs"]}}));
    site.split(items).await;
    let solo = "/projects/code/items/big-solo";
    let ask = json!({"stage": "implement", "question": "이어서 할까요?", "options": [
        {"key": "go", "label": "진행"}, {"key": "stop", "label": "중단"}]});
    site.done("POST", &format!("{solo}/ask"), ask).await;
    let big = site.item("big").await["uid"].take();
    let asks = async |uid: &Value| {
        let runs = site.get("/project-runs").await["runs"].take();
        let Value::Array(mut runs) = runs else {
            unreachable!()
        };
        runs.retain(|run| {
            run["item_uid"] == *uid && run["kind"] == "ask" && run["state"] != "settled"
        });
        runs
    };
    let choose = async |run: &Value, key: &str| {
        let id = run["id"].as_str().unwrap().parse().unwrap();
        let chosen = runs::choose(&site.pool, &site.config.workspaces, id, key, None, "시험");
        assert!(chosen.await.unwrap().0);
    };
    let uid = site.item("big-solo").await["uid"].take();
    choose(&asks(&uid).await[0], "stop").await;
    assert_eq!(site.item("big-solo").await["status"], "failed");
    for _ in 0..3 {
        site.plan("big").await;
    }
    site.build("big-store").await;
    site.build("big-show").await;
    site.plan("big").await;
    assert_eq!(site.item("big-show").await["status"], "done");
    let asked = asks(&big).await;
    assert_eq!(asked.len(), 1);
    let question = &asked[0]["input"]["ask"];
    assert_eq!(
        question["question"],
        "‘큰 이슈’에서 나눈 일감이 멈췄어요: ‘따로 하는 일’ 실패. 그 일감을 다시 열면 이어 가요. 다시 나누기를 고르면 남은 완료 기준을 새 일감으로 나눠요."
    );
    let labels: Vec<_> = question["options"].as_array().unwrap().iter().collect();
    let labels: Vec<_> = labels
        .iter()
        .map(|by| by["label"].as_str().unwrap())
        .collect();
    assert_eq!(labels, ["다시 나누기", "중단"]);
    assert_eq!(site.start("/projects/code/items/big", "close").await, None);

    let again = json!({"action": "reopen", "reason": "다시"});
    site.done("POST", &format!("{solo}/actions"), again).await;
    site.plan("big").await;
    assert!(asks(&big).await.is_empty());
    choose(&asks(&uid).await[0], "go").await;
    site.build("big-solo").await;
    site.finish("big", "close", ok(json!({"done": 1}))).await;
    assert_eq!(site.item("big").await["status"], "done");
    site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_split_file_must_be_in_main_or_made_by_an_earlier_item_pg() {
    let site = split_site().await;
    let listed = |change: &dyn Fn(&mut Value)| {
        let mut items = two_items();
        change(&mut items);
        items
    };
    let taken = site.offer(listed(&|_| ())).await;
    assert!(taken.status.is_success(), "{}", taken.json());
    let site = {
        site.close().await;
        split_site().await
    };
    let repo = tempfile::tempdir().unwrap();
    let git = |args: &str| world::git(repo.path(), args);
    git("init");
    git("config user.name tester");
    git("config user.email test@example.org");
    git("remote add origin https://github.com/owner/repo.git");
    std::fs::create_dir(repo.path().join("src")).unwrap();
    for name in ["a", "c"] {
        std::fs::write(repo.path().join(format!("src/{name}.rs")), "").unwrap();
    }
    git("add .");
    git("commit -m first");
    git("update-ref refs/remotes/origin/main HEAD");
    std::fs::write(repo.path().join("src/local.rs"), "").unwrap();
    git("add .");
    git("commit -m second");
    let path = repo.path().join("agentdesk.yaml");
    let yaml = "server: {}\ngithub:\n  repo_dirs: {'owner/repo': '.'}";
    std::fs::write(&path, yaml).unwrap();
    let mut config = crate::config::load_from_path(&path).unwrap();
    config.workspaces = site.config.workspaces.clone();
    config.projects = site.config.projects.clone();
    crate::config_live_reload::install(config);
    let gone = |id: &str, path: &str| {
        format!("{id} 일감의 {path}가 main에 없어요. 새로 만들 파일이면 new_files에도 적으세요.")
    };
    let refused = site
        .offer(listed(&|by| {
            by[0]["input"]["target_files"] = json!(["src/a.rs", "src/local.rs"]);
            by[0]["input"]["new_files"] = json!([]);
            by[1]["input"]["target_files"] = json!(["src/A.rs"]);
            by[1]["acceptance"] = json!([]);
        }))
        .await
        .refused(422, "items_invalid");
    let text = refused["error"].as_str().unwrap();
    for reason in [
        gone("store", "src/local.rs"),
        gone("show", "src/A.rs"),
        "show 일감에 완료 기준이 없어요.".to_owned(),
    ] {
        assert!(text.contains(&reason), "{text}");
    }
    let apart = |by: &mut Value| {
        by[1]["input"]["target_files"] = json!(["src/b.rs"]);
        by[1]["depends_on"] = json!([]);
        by[1]["required_results"] = json!({});
    };
    let refused = site
        .offer(listed(&apart))
        .await
        .refused(422, "items_invalid");
    assert_eq!(refused["error"], gone("show", "src/b.rs"));
    let after = |by: &mut Value| by[1]["input"]["target_files"] = json!(["src/b.rs"]);
    let taken = site.offer(listed(&after)).await;
    assert!(taken.status.is_success(), "{}", taken.json());
    site.close().await;
}

fn shared_check(project: &str, revision: i64) -> Value {
    json!({"use": {"project": project, "revision": revision, "name": "검사 묶음",
        "stages": ["check"], "bind": {"make": "write"}}})
}

fn with_shared(entry: Value) -> Value {
    json!({"pipeline": "doc", "stages": [
        {"id": "write", "name": "쓰기", "run": {"tool": "write"}, "outputs": {"doc": "data"}},
        entry]})
}

impl Site {
    async fn shared_projects(&self) {
        self.project("base", "checked").await;
        let project =
            json!({"id": "doc", "workspace_id": "lab", "name": "문서", "status": "active"});
        let body = json!({"project": project, "pipeline": with_shared(shared_check("base", 1))});
        self.done("POST", "/projects", body).await;
    }

    async fn save_pipeline(&self, id: &str, revision: i64, definition: &Value) {
        let save =
            json!({"definition": definition, "expected_revision": revision, "reason": "고침"});
        let path = format!("/projects/{id}/pipeline");
        self.done("PUT", &path, save).await;
    }

    async fn hide_base(&self) {
        self.sql("INSERT INTO dashboard_users (id, name, color, role, discord_user_id) VALUES ('u_other', '다른 사람', '#123456', 'member', '82')")
            .await;
        self.sql("UPDATE projects SET private = true, owner_user_id = 'u_other' WHERE id = 'base'")
            .await;
    }
}

#[tokio::test]
async fn private_origin_is_indistinguishable_from_missing_project_pg() {
    let site = Site::open().await;
    site.shared_projects().await;
    site.hide_base().await;
    site.sql("UPDATE projects SET owner_user_id = 'u_other' WHERE id = 'doc'")
        .await;
    site.project("own", "checked").await;
    let ask = async |entry: Value, reason: &str| {
        let save = json!({"definition": with_shared(entry), "expected_revision": 1,
            "reason": "확인", "dry_run": true});
        let refused = site.send("PUT", "/projects/own/pipeline", save).await;
        refused.refused(422, reason).to_string()
    };
    let missing = ask(shared_check("nobody", 1), "shared_stage_missing").await;
    let private = ask(shared_check("base", 1), "shared_stage_missing").await;
    assert_eq!(private.replace("base", "nobody"), missing);
    let mut nested = shared_check("doc", 1);
    nested["use"]["bind"] = json!({"write": "write"});
    let nested = ask(nested, "shared_stage_nested").await;
    assert!(!nested.contains("base"), "{nested}");
    site.close().await;
}

#[tokio::test]
async fn use_and_detach_save_replies_include_expanded_definition_and_uses_pg() {
    let site = Site::open().await;
    site.shared_projects().await;
    let path = "/projects/doc/pipeline";
    let mut base = pipeline("checked");
    base["stages"][1]["pass"][0]["value"] = json!(8);
    site.save_pipeline("base", 1, &base).await;
    let plain = site.get(path).await["pipeline"]["definition"].take();
    let mut save = json!({"definition": with_shared(shared_check("base", 2)),
        "expected_revision": 1, "reason": "올리기", "dry_run": true});
    let raised = site.done("PUT", path, save.clone()).await;
    let gate = &raised["definition"]["stages"][1]["pass"][0];
    assert_eq!(
        (&gate["value"], &raised["uses"][0]["revision"]),
        (&json!(8), &json!(2))
    );
    save["definition"] = plain.clone();
    let kept = site.done("PUT", path, save.clone()).await;
    assert!(kept.get("definition").is_none() && kept.get("uses").is_none());
    save["detach"] = json!(["검사 묶음"]);
    let detached = site.done("PUT", path, save).await;
    assert_eq!(
        (&detached["definition"], &detached["uses"]),
        (&plain, &json!([]))
    );
    site.close().await;
}

#[tokio::test]
async fn shared_stages_are_stored_plain_with_their_origin_and_refused_alike_in_a_preview_pg() {
    let site = Site::open().await;
    site.shared_projects().await;
    let path = "/projects/doc/pipeline";
    let shown = site.get(path).await;
    let mut check = pipeline("checked")["stages"][1].take();
    check["judges"] = json!("write");
    assert_eq!(shown["pipeline"]["definition"], with_shared(check));
    let uses = json!([shared_check("base", 1)["use"]]);
    assert_eq!(shown["pipeline"]["uses"], uses);
    assert!(shown.get("updates").is_none());

    let project = json!({"id": "secret", "workspace_id": "lab", "name": "비공개", "private": true});
    let body = json!({"project": project, "pipeline": pipeline("checked")});
    site.done("POST", "/projects", body).await;
    sqlx::query("INSERT INTO dashboard_users (id, name, color, role, discord_user_id) VALUES ('u_other', '다른 사람', '#123456', 'member', '82')")
        .execute(&site.pool).await.unwrap();
    sqlx::query("UPDATE projects SET owner_user_id = 'u_other' WHERE id = 'secret'")
        .execute(&site.pool)
        .await
        .unwrap();
    let mut nested = shared_check("doc", 1);
    nested["use"]["bind"] = json!({});
    let mut unknown = shared_check("base", 1);
    unknown["use"]["stages"] = json!(["nothing"]);
    let refusals = [
        ("doc", shared_check("base", 9), "shared_stage_missing"),
        ("doc", shared_check("nobody", 1), "shared_stage_missing"),
        ("doc", unknown, "shared_stage_missing"),
        ("doc", shared_check("doc", 1), "shared_stage_self"),
        ("base", nested, "shared_stage_nested"),
        ("doc", shared_check("secret", 1), "shared_stage_missing"),
    ];
    for (id, entry, reason) in refusals {
        for dry_run in [true, false] {
            let save = json!({"definition": with_shared(entry.clone()), "expected_revision": 1,
                "reason": "교체", "dry_run": dry_run});
            let path = format!("/projects/{id}/pipeline");
            let refused = site.send("PUT", &path, save).await.refused(422, reason);
            if reason == "shared_stage_nested" {
                assert_eq!(refused["context"]["origin"], uses[0]);
            }
        }
    }
    sqlx::query("UPDATE projects SET owner_user_id = 'u_owner' WHERE id = 'secret'")
        .execute(&site.pool)
        .await
        .unwrap();
    let save = json!({"definition": with_shared(shared_check("secret", 1)),
        "expected_revision": 1, "reason": "교체", "dry_run": true});
    assert_eq!(site.done("PUT", path, save).await["dry_run"], true);

    let copy = json!({"id": "copy", "workspace_id": "lab", "name": "복사"});
    let copy = json!({"project": copy, "pipeline_from": "doc"});
    site.done("POST", "/projects", copy).await;
    let copied = site.get("/projects/copy/pipeline").await;
    assert_eq!(copied["pipeline"]["uses"], uses);
    site.close().await;
}

#[tokio::test]
async fn a_shared_stage_is_edited_only_after_its_group_is_detached_pg() {
    let site = Site::open().await;
    site.shared_projects().await;
    let path = "/projects/doc/pipeline";
    let mut definition = site.get(path).await["pipeline"]["definition"].take();
    definition["stages"][0]["name"] = json!("새로 쓰기");
    site.save_pipeline("doc", 1, &definition).await;
    let kept = site.get(path).await["pipeline"]["uses"].take();
    assert_eq!(kept, json!([shared_check("base", 1)["use"]]));
    definition["stages"][1]["pass"][0]["value"] = json!(1);
    let mut save = json!({"definition": definition, "expected_revision": 2, "reason": "합격선", "dry_run": true});
    for dry_run in [true, false] {
        save["dry_run"] = json!(dry_run);
        let refused = site.send("PUT", path, save.clone()).await;
        let refused = refused.refused(422, "shared_stage_changed");
        let context = &refused["context"];
        let told = ["stage", "project", "name"].map(|key| &context[key]);
        assert_eq!(told, ["check", "base", "검사 묶음"]);
    }
    save["detach"] = json!(["검사 묶음"]);
    assert_eq!(site.done("PUT", path, save.clone()).await["revision"], 3);
    let shown = site.get(path).await["pipeline"].take();
    assert!(shown.get("uses").is_none());
    assert_eq!(shown["definition"], definition);
    save["expected_revision"] = json!(3);
    site.send("PUT", path, save)
        .await
        .refused(422, "shared_stage_unknown");
    site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn enabling_screen_gate_blocks_legacy_landing_even_without_landing_metrics_pg() {
    use crate::test_support::wait::await_within;
    let world = world::World::with(|source| {
        source["workspaces"]["lab"]["landing_rules"] =
            json!({"tools":["land"],"verifier":"check","input":"make.doc"});
        source["workspaces"]["lab"]["tools"]["check"]["measures"] =
            json!(["score", "production_scale", "workload_size", "before_after"]);
    })
    .await;
    world.project("screen", world::headless()).await;
    world.add("screen", "legacy", "화면 확인").await;
    let mut config = (*world.site.config).clone();
    config
        .workspaces
        .get_mut("lab")
        .unwrap()
        .landing_rules
        .as_mut()
        .unwrap()
        .screen_check = true;
    let config = Arc::new(config);
    let engine = tick_engine(&world, Some(world.bots()));
    let runner = world.runner();
    for _ in 0..8 {
        engine.tick(&config).await.unwrap();
        for task in runner.round(&config).await.unwrap().1 {
            await_within(task, WAIT_CAP).await.unwrap();
        }
        if item_runs(&world, "screen", "legacy")
            .await
            .iter()
            .any(|run| run["stage_id"] == "land" && run["outcome"] == "errored")
        {
            break;
        }
    }
    let runs = item_runs(&world, "screen", "legacy").await;
    assert!(runs.iter().any(|run| {
        run["stage_id"] == "land"
            && run["outcome"] == "errored"
            && run["evidence"]["error"]
                .as_str()
                .is_some_and(|why| why.contains("screen_gate_missing"))
    }));
    assert!(world.calls("land-legacy").is_empty());
    world.site.close().await;
}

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
use super::error;
use crate::config::{Config, set_agentdesk_root_for_test};
use crate::db::projects::{conflict, invalid, missing};
use crate::db::test_postgres_db::TestPostgresDb;
use crate::services::project_engine::retention::sweep;
#[cfg(unix)]
use crate::test_support::wait::{WAIT_CAP, poll_within};

mod board;
#[cfg(unix)]
mod loops;
#[cfg(unix)]
mod recovery_tests;
#[cfg(unix)]
mod rules;
#[cfg(unix)]
mod waits;
#[cfg(unix)]
mod world;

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
        config.projects = serde_json::from_value(source["projects"].clone()).unwrap();
        config.workspaces = serde_json::from_value(source["workspaces"].clone()).unwrap();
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
}

#[test]
fn a_store_error_answers_with_its_own_reason_and_context() {
    for (refused, status, code) in [
        (invalid("odd", "안 됩니다."), 422, "validation"),
        (conflict("busy", "겹칩니다."), 409, "conflict"),
        (missing("item", "a"), 404, "not_found"),
    ] {
        let refused = refused.with_context("move", json!({"with": ["a"]}));
        let body = json!({"error": refused.message, "code": code, "context": refused.context});
        let answer = error(refused);
        assert_eq!(
            (answer.status().as_u16(), answer.to_json_value()),
            (status, body)
        );
    }
    let answer = error(sqlx::Error::PoolClosed);
    let body = json!({"error": "project store failed", "code": "database", "context": {}});
    assert_eq!(
        (answer.status().as_u16(), answer.to_json_value()),
        (500, body)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn registered_tools_receive_the_assigned_branch_and_close_policy_pg() {
    let world = world::World::open().await;
    let server = world.serve(world::SOON);
    world.project("code", world::headless()).await;
    for (id, closes_issue) in [("keep", false), ("close", true)] {
        let body = json!({
            "id": id, "title": "초안", "priority": "1",
            "acceptance": [{"id": "done", "text": "된다"}],
            "repo": "Owner/Repo", "issue_number": 7, "closes_issue": closes_issue,
        });
        let created = world.site.done("POST", "/projects/code/items", body).await;
        let uid = created["item"]["uid"].as_str().unwrap();
        assert_eq!(world.steps("code", id).await, world::PASSED);
        let lane = world.called(&format!("lane-{id}"), 1).await;
        let land = world.called(&format!("land-{id}"), 1).await;
        let assigned = &lane[0]["assignment"]["branch"];
        let item = &land[0]["runs"][0]["item"];
        assert_eq!(assigned, &json!(format!("project/{id}-{}", &uid[..8])));
        assert_eq!(&item["branch"], assigned);
        assert_eq!(item["closes_issue"].as_bool(), Some(closes_issue));
    }
    world.close(server).await;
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
    let declared = json!({"landing_metrics": ["latency_ms"]});
    for (id, input, reply, failure) in [
        ("unclassified", json!({}), json!({"score": 1}), None),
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
            "complete",
            declared,
            json!({
                "score": 1, "production_scale": true, "workload_size": 50_000,
                "before_after": {"latency_ms": {"before": 15.0, "after": 10.0}}
            }),
            None,
        ),
    ] {
        world.answers(
            &format!("check-{id}"),
            &json!({"status": "ok", "measures": reply}),
        );
        let item = world
            .site
            .done(
                "POST",
                "/projects/proof/items",
                json!({
                    "id": id, "title": "초안", "priority": "1",
                    "acceptance": [{"id": "done", "text": "된다"}],
                    "input": input,
                }),
            )
            .await;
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
async fn paused_build_node_keeps_commit_lanes_unclaimed_and_runs_other_stages_pg() {
    let mut world = world::World::with(|source| {
        source["projects"]["paused_build_nodes"] = json!(["here"]);
        source["workspaces"]["lab"]["pause_safe_tools"] = json!(["check"]);
    })
    .await;
    let server = world.serve(world::SOON);
    world.answers("lane-build", &world::built());
    world
        .shaped("paused", world::headless(), world::commits)
        .await;
    world.add("paused", "build", "초안").await;
    let waits = |runs: &Value| runs[0]["stage_id"] == "make" && runs[0]["state"] == "reserved";
    world.until("/project-runs", "runs", waits).await;
    for (project, writer) in [("talk", world::thread()), ("probe", world::headless())] {
        let checked = |body: &mut Value| {
            let stages = body["pipeline"]["stages"].as_array_mut();
            stages.unwrap().truncate(2);
        };
        world.shaped(project, writer, checked).await;
        world.add(project, project, "초안").await;
        if project == "talk" {
            let turn = world.turn().await;
            world.write(&turn).await;
        }
        let steps = world.steps(project, project).await;
        assert_eq!(steps, ["make passed", "check passed"]);
    }
    assert!(world.calls("lane-build").is_empty());

    let mut config = (*world.site.config).clone();
    config.projects.paused_build_nodes.clear();
    crate::config_live_reload::install(config);
    assert_eq!(world.steps("paused", "build").await, world::PASSED);
    world.called("lane-build", 1).await;
    world.close(server).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_paused_make_frees_project_and_lane_seats_in_the_same_tick_pg() {
    use crate::db::projects::runs;
    use crate::services::project_engine::Engine;
    let world = world::World::with(|source| {
        source["projects"]["paused_build_nodes"] = json!(["here"]);
        source["workspaces"]["lab"]["pause_safe_tools"] = json!(["check"]);
    })
    .await;
    world.shaped("code", world::headless(), |body| {
        body["project"]["max_active_items"] = json!(1);
        body["pipeline"]["stages"] = json!([
            {"id":"design","name":"설계","run":{"agent":"writer","brief":"설계한다"},"outputs":{"doc":"data"},"optional":true},
            {"id":"make","name":"구현","needs":["design"],"run":{"agent":"writer","brief":"만든다"},"outputs":{"doc":"data","commit":"commit"}},
            {"id":"package","name":"등록 도구","needs":["design"],"run":{"tool":"land"},"outputs":{"main":"data"}}
        ]);
    }).await;
    let pool = &world.site.pool;
    let config = &world.site.config;
    let engine = Engine {
        close_decision: crate::services::discord::decisions::project::conclude,
        pool: pool.clone(),
        node: world.node.to_owned(),
        bots: None,
    };
    let mine = async |id: &str| {
        let item = world.site.get(&format!("/projects/code/items/{id}")).await["item"].take();
        world.runs(&item).await
    };
    world.add("code", "first", "초안").await;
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
        token,
        &json!({"status":"ok","outputs":{"doc":{"text":"초안"}}}),
        "fixture",
        crate::services::git::worktree_resolver::clean_review,
    )
    .await
    .unwrap();

    world.add("code", "second", "초안").await;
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
async fn overbooked_after_pause(role: Value) -> (world::World, Config) {
    use crate::db::projects::runs;
    let world = world::World::with(|source| {
        source["projects"]["paused_build_nodes"] = json!(["here"]);
        source["projects"]["max_agent_runs"] = json!(2);
    })
    .await;
    world
        .shaped("code", role, |body| {
            body["project"]["max_active_items"] = json!(1);
            body["pipeline"]["stages"] = json!([
                {"id": "design", "name": "설계", "optional": true,
                 "run": {"agent": "writer", "brief": "설계한다"}, "outputs": {"doc": "data"}},
                {"id": "package", "name": "착지 도구", "needs": ["design"],
                 "run": {"tool": "land"}, "outputs": {"main": "data"}},
            ]);
        })
        .await;
    let mut config = (*world.site.config).clone();
    let take = async |config: &Config, id: &str, stage: &str| {
        let runs = item_runs(&world, "code", id).await;
        let run = runs.iter().find(|run| run["stage_id"] == stage).unwrap();
        let run = run["id"].as_str().unwrap().parse().unwrap();
        let seats = &config.projects.resources;
        let taken = runs::consume(&world.site.pool, &config.workspaces, seats, run, world.node);
        taken.await.unwrap()
    };
    let engine = tick_engine(&world, None);
    world.add("code", "first", "초안").await;
    engine.tick(&config).await.unwrap();
    let design = take(&config, "first", "design").await.remove(0);
    let token = design.evidence["token"].as_str();
    let made = json!({"status": "ok", "outputs": {"doc": {"text": "초안"}}});
    let (pool, workspaces) = (&world.site.pool, &config.workspaces);
    use crate::services::git::worktree_resolver::clean_review;
    runs::submit(
        pool,
        workspaces,
        design.id,
        token,
        &made,
        "fixture",
        clean_review,
    )
    .await
    .unwrap();
    world.add("code", "second", "초안").await;
    engine.tick(&config).await.unwrap();

    config.projects.paused_build_nodes.clear();
    config.projects.max_agent_runs = 1;
    assert_eq!(take(&config, "first", "package").await.len(), 1);
    assert!(take(&config, "second", "design").await.is_empty());
    (world, config)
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
        close_decision: crate::services::discord::decisions::project::conclude,
        pool: world.site.pool.clone(),
        node: world.node.to_owned(),
        bots,
    }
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
async fn a_capped_reservation_leaves_the_idle_lane_to_other_projects_pg() {
    let (world, config) = overbooked_after_pause(world::headless()).await;
    let second = item_runs(&world, "code", "second").await;
    let aged = "UPDATE stage_runs SET reserved_at=NOW()-INTERVAL '11 minutes' WHERE id=$1";
    world.sql(aged, &second[0]).await;
    world.shaped("probe", world::headless(), observes).await;
    world.add("probe", "p1", "초안").await;
    let engine = tick_engine(&world, None);
    engine.tick(&config).await.unwrap();
    let probe = item_runs(&world, "probe", "p1").await;
    assert_eq!(probe.len(), 1);
    assert_eq!(probe[0]["state"], "reserved");
    engine.tick(&config).await.unwrap();
    let second = world.site.get("/projects/code/items/second").await["item"].clone();
    let waits = second["status_reason"]["waiting"].as_array();
    assert!(!waits.is_some_and(|by| by.iter().any(|by| by["reason"] == "no_node")));
    world.site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn unconsumed_reservations_over_the_project_cap_hold_no_extra_lane_pg() {
    let world = world::World::with(|source| {
        source["projects"]["paused_build_nodes"] = json!(["mac", "wsl"]);
        source["projects"]["resources"]["lane"] = json!(2);
        source["workspaces"]["lab"]["nodes"] = json!(["mac", "wsl"]);
    })
    .await;
    let mut config = (*world.site.config).clone();
    config.cluster.enabled = true;
    sqlx::query("INSERT INTO worker_nodes (instance_id, last_heartbeat_at) VALUES ('mac', NOW())")
        .execute(&world.site.pool)
        .await
        .unwrap();
    world
        .shaped("code", world::headless(), |body| {
            body["project"]["max_active_items"] = json!(1);
            observes(body);
            world::commits(body);
        })
        .await;
    let engine = tick_engine(&world, None);
    for id in ["first", "second"] {
        world.add("code", id, "초안").await;
        engine.tick(&config).await.unwrap();
        assert_eq!(item_runs(&world, "code", id).await[0]["state"], "reserved");
    }

    config
        .projects
        .paused_build_nodes
        .retain(|node| node == "mac");
    world.shaped("probe", world::headless(), observes).await;
    for id in ["p1", "p2"] {
        world.add("probe", id, "초안").await;
    }
    engine.tick(&config).await.unwrap();
    let mut held = item_runs(&world, "probe", "p1").await;
    held.extend(item_runs(&world, "probe", "p2").await);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0]["state"], "reserved");
    world.site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_capped_thread_reservation_leaves_its_slot_to_the_next_project_pg() {
    let (world, config) = overbooked_after_pause(world::thread()).await;
    world.shaped("probe", world::thread(), observes).await;
    world.add("probe", "p1", "초안").await;
    let mut roomy = config.clone();
    roomy.projects.max_agent_runs = 2;
    let quiet = tick_engine(&world, None);
    quiet.tick(&roomy).await.unwrap();
    assert_eq!(
        item_runs(&world, "probe", "p1").await[0]["state"],
        "reserved"
    );
    let live = tick_engine(&world, Some(world.bots()));
    live.tick(&config).await.unwrap();
    let second = item_runs(&world, "code", "second").await;
    assert_eq!(second[0]["state"], "reserved");
    assert_eq!(
        item_runs(&world, "probe", "p1").await[0]["state"],
        "started"
    );
    world.site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn an_unrelated_paused_node_does_not_hide_an_active_workspaces_lane_pg() {
    use crate::services::project_engine::Engine;
    let world = world::World::with(|source| {
        source["projects"]["paused_build_nodes"] = json!(["other-node"]);
        source["projects"]["resources"]["lane_alt"] = json!(1);
        source["workspaces"]["lab"]["nodes"] = json!(["active-node"]);
        source["workspaces"]["lab"]["tools"]["lane"]["lane"] = json!(["claude", "codex"]);
        let mut alt = source["workspaces"]["lab"]["tools"]["lane"].clone();
        alt["resource"] = json!("lane_alt");
        source["workspaces"]["lab"]["tools"]["lane_alt"] = alt;
    })
    .await;
    let pool = &world.site.pool;
    let mut config = (*world.site.config).clone();
    config.cluster.enabled = true;
    sqlx::query(
        "INSERT INTO worker_nodes (instance_id, last_heartbeat_at) VALUES ('active-node', NOW())",
    )
    .execute(pool)
    .await
    .unwrap();
    let engine = Engine {
        close_decision: crate::services::discord::decisions::project::conclude,
        pool: pool.clone(),
        node: "active-node".to_owned(),
        bots: None,
    };
    world
        .shaped("build", world::headless(), world::commits)
        .await;
    world.add("build", "b1", "초안").await;
    engine.tick(&config).await.unwrap();
    let build = world.site.get("/projects/build/items/b1").await["item"].clone();
    let first = world.runs(&build).await;
    assert_eq!(first[0]["state"], "reserved");
    assert_eq!(first[0]["executor"]["lane"], "lane");

    world
        .shaped(
            "review",
            json!({"lane":"lane","provider":"codex"}),
            |body| {
                body["pipeline"]["roles"]["writer"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"lane":"lane_alt","provider":"codex"}));
            },
        )
        .await;
    world.add("review", "r1", "초안").await;
    engine.tick(&config).await.unwrap();
    let review = world.site.get("/projects/review/items/r1").await["item"].clone();
    let reserved = world.runs(&review).await;
    assert_eq!(reserved[0]["executor"]["lane"], "lane_alt");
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
    world.answers("lane-ship", &world::built());
    world.answers("land-ship", &world::pending(json!("merging")));
    world.answers("lane-live", &world::pending(json!({"session": "live"})));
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
    world.answers("lane-live", &world::built());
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
    lab.pause_safe_tools.insert("check".to_owned());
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
async fn a_finished_project_tells_its_owner_once_even_after_a_restart_pg() {
    let world = world::World::open().await;
    world.flag("land-two.hold");
    let server = world.serve(world::SOON);
    world.project("code", world::headless()).await;
    for id in ["one", "two"] {
        world.add("code", id, "초안").await;
    }
    world.steps("code", "one").await;
    world.called("land-two", 1).await;
    world.lift("land-two.hold");
    world.steps("code", "two").await;
    world.told(&[("4242", "code")]).await;
    drop(server);
    let server = world.serve(world::SOON);
    world.project("followup", world::headless()).await;
    world.add("followup", "three", "초안").await;
    world.steps("followup", "three").await;
    world.told(&[("4242", "code"), ("4242", "followup")]).await;
    world.close(server).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_project_that_takes_in_finished_work_tells_its_owner_pg() {
    let world = world::World::open().await;
    let server = world.serve(world::SOON);
    for id in ["code", "tools"] {
        world.project(id, world::headless()).await;
    }
    world.add("code", "one", "초안").await;
    world.steps("code", "one").await;
    world.told(&[("4242", "code")]).await;
    let path = "/projects/code/items/one";
    let revision = world.site.get(path).await["item"]["revision"].take();
    let to = json!({"to_project": "tools", "expected_revision": revision, "reason": "옮긴다"});
    world.site.done("POST", &format!("{path}/move"), to).await;
    world.told(&[("4242", "code"), ("4242", "tools")]).await;
    world.close(server).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_finished_project_tells_the_owner_it_was_just_given_pg() {
    let world = world::World::open().await;
    let server = world.serve(world::SOON);
    world.project("code", world::headless()).await;
    let reach = async |channel: Option<&str>| {
        sqlx::query("UPDATE agents SET discord_channel_id = $1 WHERE id = 'lab-agent'")
            .bind(channel)
            .execute(&world.site.pool)
            .await
            .unwrap();
    };
    reach(None).await;
    world.add("code", "one", "초안").await;
    world.steps("code", "one").await;
    let mut change = world.site.pool.begin().await.unwrap();
    sqlx::query("UPDATE projects SET decision_agent = 'loose' WHERE id = 'code'")
        .execute(&mut *change)
        .await
        .unwrap();
    reach(Some("4242")).await;
    let telling = async || {
        let blocked = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                       WHERE datname = current_database() AND wait_event_type = 'Lock')";
        let blocked = sqlx::query_scalar::<_, bool>(blocked).fetch_one(&world.site.pool);
        let blocked = blocked.await.unwrap();
        let idle = || "nothing waits for the change".to_owned();
        blocked.then_some(()).ok_or_else(idle)
    };
    poll_within(telling, WAIT_CAP, "a notice held by the change")
        .await
        .unwrap();
    change.commit().await.unwrap();
    world.told(&[("4343", "code")]).await;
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

#[cfg(unix)]
#[tokio::test]
async fn a_failed_only_graph_does_not_announce_completion_when_an_independent_project_finishes_pg()
{
    use world::{SOON, World, headless};
    let world = World::open().await;
    let server = world.serve(SOON);
    world
        .shaped("broken", headless(), |body| {
            body["pipeline"]["stages"][0]["limit"] = json!(1);
            body["pipeline"]["stages"][0]["on_limit"] = json!(["retry", "stop"]);
            body["pipeline"]["stages"][1]["run"]["with"] = json!({});
        })
        .await;
    world.add("broken", "bad", "없는 제목").await;
    let question = world.question("broken", "bad").await;
    world.decide(&question, Some("stop")).await;
    world.status("broken", "bad", "failed").await;
    world.project("healthy", headless()).await;
    world.add("healthy", "ok", "초안").await;
    world.status("healthy", "ok", "done").await;
    world.told(&[("4242", "healthy")]).await;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_events WHERE project_id='broken' AND kind='project_done'",
    )
    .fetch_one(&world.site.pool)
    .await
    .unwrap();
    assert_eq!(count, 0);
    world.close(server).await;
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
async fn an_item_goes_from_creation_to_done_over_http_pg() {
    let site = Site::open().await;
    let project = json!({"id": "code", "workspace_id": "lab", "name": "코드", "status": "active"});
    let body = json!({"project": project, "pipeline": pipeline("batched")});
    site.done("POST", "/projects", body).await;
    let owner = json!({"owner": "coord", "reason": "이관"});
    site.done("PUT", "/projects/code/stages/land/owner", owner)
        .await;
    let items = "/projects/code/items";
    let draft = site
        .done("POST", items, json!({"id": "fix", "title": "고침"}))
        .await;
    assert_eq!(draft["item"]["status"], "draft");
    let ready = json!({
        "expected_revision": 1, "priority": "0'", "acceptance": [{"id": "done", "text": "된다"}]});
    let ready = site.done("PATCH", "/projects/code/items/fix", ready).await;
    assert_eq!(
        (&ready["item"]["status"], &ready["item"]["board_stage"]),
        (&json!("ready"), &json!("$todo"))
    );
    let other = json!({"id": "docs", "workspace_id": "lab", "name": "문서"});
    let other = json!({"project": other, "pipeline": pipeline("batched")});
    site.done("POST", "/projects", other).await;
    let guide = json!({"id": "guide", "title": "안내"});
    site.done("POST", "/projects/docs/items", guide).await;
    let needs = json!({"expected_revision": 2, "depends_on": ["guide"]});
    let refused = site.send("PATCH", "/projects/code/items/fix", needs).await;
    let refused = refused.refused(422, "dependency_in_other_project");
    let way = json!({
        "method": "POST", "path": "/api/projects/code/items/fix/move",
        "body": {"to_project": "docs", "with": [], "dry_run": true}});
    assert_eq!(
        (&refused["code"], &refused["context"]["move"]),
        (&json!("validation"), &way)
    );
    let next = site.get("/projects/code/next?owner=coord").await;
    assert_eq!(next["next"][0]["stage_id"], "land");
    assert_eq!(site.get("/project-runs").await["runs"], json!([]));
    let start = format!("{items}/fix/runs");
    let start = async |stage: &str| site.send("POST", &start, json!({"stage": stage})).await;
    start("none").await.refused(409, "stage_owned_by_server");
    let claimed = start("land").await.json()["run"]["id"].take();
    assert_eq!(start("land").await.json()["run"]["id"], claimed);
    let run = claimed.as_str().unwrap();
    let path = format!("/project-runs/{run}/result");
    let report = json!({"report": {"status": "ok", "outputs": {"pr": 7}}});
    let odd = json!({"report": {"status": "ok", "outputs": {}}});
    assert_eq!(
        site.send("POST", &path, odd).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        site.done("POST", &path, report.clone()).await["accepted"],
        true
    );
    assert_eq!(site.done("POST", &path, report).await["accepted"], false);
    let shown = site.get(&format!("/project-runs/{run}")).await;
    assert_eq!(shown["run"]["outcome"], "passed");
    assert_eq!(site.get(items).await["items"][0]["status"], "done");
    let redo = json!({"action": "redo", "stage": "land", "reason": "다시"});
    let again = site
        .done("POST", "/projects/code/items/fix/actions", redo)
        .await;
    assert_eq!(again["item"]["status"], "running");
    let shadow = crate::db::projects::events::list(&site.pool, "code", Some("would_start"), 0)
        .await
        .unwrap();
    assert_eq!(shadow[0].payload, json!({"stage": "land", "key": ""}));
    let stop = json!({"mode": "finish", "reason": "점검"});
    let stopped = site.done("POST", "/projects/code/stop", stop).await;
    assert_eq!(stopped["project"]["control"], "stopped");
    let resumed = site
        .done("POST", "/projects/code/resume", json!({"reason": "끝"}))
        .await;
    assert_eq!(resumed["project"]["control"], "running");
    site.send("GET", "/projects/none", Value::Null)
        .await
        .refused(404, "project_not_found");
    site.close().await;
}

#[tokio::test]
async fn an_artifact_comes_back_from_the_node_that_holds_it_pg() {
    let root = tempfile::tempdir().unwrap();
    let _root = set_agentdesk_root_for_test(root.path());
    let site = Site::open().await;
    let body = Body::from("bytes");
    let stored = site
        .raw(Method::PUT, "/project-artifacts?name=a.html", true, body)
        .await;
    let stored = stored.json();
    let hash = "sha256:277089d91c0bdf4f2e6862ba7e4a07605119431f5d13f726dd352b06f1b206a9";
    assert_eq!(stored["artifact"]["hash"], hash);
    let path = format!("/project-artifacts/{hash}");
    let found = site.raw(Method::GET, &path, false, Body::empty()).await;
    assert_eq!(found.bytes, b"bytes");
    assert_eq!(found.headers[header::CONTENT_DISPOSITION], "attachment");
    assert_eq!(found.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    sqlx::query("UPDATE artifacts SET node_id = 'there'")
        .execute(&site.pool)
        .await
        .unwrap();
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

#[tokio::test]
async fn a_refused_save_leaves_the_revision_pg() {
    let site = Site::open().await;
    let project = json!({"id":"doc","workspace_id":"lab","name":"문서"});
    let mut definition = pipeline("checked");
    definition["roles"] = pipeline("reviewed")["roles"].clone();
    site.done(
        "POST",
        "/projects",
        json!({"project":project,"pipeline":definition}),
    )
    .await;
    let path = "/projects/doc/pipeline";
    let save = json!({"definition":definition,"expected_revision":1,"reason":"검증"});
    let read = site.get(path).await;
    let options = &read["options"];
    let tools = &site.config.workspaces["lab"].tools;
    let actions = options["actions"].as_array().unwrap();
    let values = |rows: &Value| -> Vec<String> {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| {
                assert!(
                    row["description"]
                        .as_str()
                        .unwrap()
                        .chars()
                        .any(|c| ('가'..='힣').contains(&c))
                );
                row["value"].as_str().unwrap().to_owned()
            })
            .collect()
    };
    let mut expected = vec![String::new()];
    expected.extend(
        tools
            .iter()
            .filter(|(_, t)| t.lane.is_empty())
            .map(|(id, _)| id.clone()),
    );
    assert_eq!(values(&options["actions"]), expected);
    for action in &actions[1..] {
        let tool = &tools[action["value"].as_str().unwrap()];
        assert_eq!(values(&action["measures"]), tool.measures);
        assert_eq!(values(&action["failures"]), tool.fail_classes);
        assert!(action.get("argv").is_none());
    }
    assert_eq!(values(&options["roles"]), ["judge"]);
    assert_eq!(options["roles"][0]["models"][0]["provider"], "Codex");
    assert_eq!(values(&options["stages"]), ["make", "check", "ship"]);
    assert_eq!(values(&options["operators"]), ["==", "<=", ">="]);
    for (first, need, at, detail) in [
        (0, "ship", "stages.make", "만들기 → 내보내기 → 만들기"),
        (2, "ship", "stages.ship", "내보내기 → 만들기 → 내보내기"),
        (0, "check", "stages.make", "만들기 → 검사 → 만들기"),
    ] {
        let mut cycle = save.clone();
        let stages = cycle["definition"]["stages"].as_array_mut().unwrap();
        stages[0]["needs"] = json!([need]);
        stages.swap(0, first);
        let refused = site
            .send("PUT", path, cycle)
            .await
            .refused(422, "pipeline_invalid");
        let problem = &refused["context"]["problems"][0];
        assert_eq!(problem["code"], "cycle");
        assert_eq!(problem["at"], at);
        assert_eq!(problem["detail"], detail);
    }
    for (field, value) in [
        ("/stages/0/run/tool", json!("absent")),
        ("/stages/1/pass/0/measure", json!("absent")),
        (
            "/stages/0/run",
            json!({"tool":"write","with":{"extra":true}}),
        ),
        ("/stages/0/run", json!({"tool":"write","extra":true})),
    ] {
        let mut bad = save.clone();
        let parameter = value.get("with").is_some();
        *bad["definition"].pointer_mut(field).unwrap() = value;
        let refused = site
            .send("PUT", path, bad)
            .await
            .refused(422, "pipeline_invalid");
        if parameter {
            assert_eq!(
                refused["context"]["problems"][0],
                json!({
                    "at":"stages.make.run.with", "code":"unknown_name", "detail":"extra"
                })
            );
        }
    }
    let mut bad = save.clone();
    bad["reason"] = json!(" ");
    site.send("PUT", path, bad.clone())
        .await
        .refused(422, "reason_missing");
    bad.as_object_mut().unwrap().remove("reason");
    site.send("PUT", path, bad)
        .await
        .refused(400, "invalid_body");
    site.raw(Method::PUT, path, false, Body::from(save.to_string()))
        .await
        .refused(403, "actor_required");
    let result = site.get(path).await;
    assert_eq!(result["pipeline"]["revision"], 1);
    assert_eq!(result["pipeline"]["definition"], definition);
    site.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_replaced_model_stays_offered_while_its_lane_is_registered_pg() {
    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard(lock);
    let mut source = serde_yaml::from_str(FIXTURE).unwrap();
    world::also_codex(&mut source);
    let site = Site::of(&source).await;
    let (lane, thread) = (world::headless(), world::thread());
    let unused = json!({"lane": "lane", "provider": "claude", "model": "opus"});
    let mut definition = pipeline("reviewed");
    definition["roles"]["judge"] = json!([lane, thread]);
    definition["roles"]["judge"][0]["level"] = json!("top");
    let project = json!({"id": "doc", "workspace_id": "lab", "name": "문서"});
    let body = json!({"project": project, "pipeline": definition});
    site.done("POST", "/projects", body).await;
    let path = "/projects/doc/pipeline";
    definition["roles"]["judge"] = json!([world::codex(), world::codex()]);
    let save = json!({"definition": definition, "expected_revision": 1, "reason": "교체"});
    site.done("PUT", path, save).await;
    let models = async || site.get(path).await["options"]["roles"][0]["models"].take();
    let offers = |models: &Value, by: &Value| {
        let mut listed = models.as_array().unwrap().iter();
        listed.any(|model| model["by"] == *by)
    };
    let listed = models().await;
    for by in [&lane, &thread, &unused, &world::codex()] {
        assert!(offers(&listed, by), "{by} is not in {listed}");
    }

    let mut config = (*site.config).clone();
    let lab = config.workspaces.get_mut("lab").unwrap();
    lab.tools.get_mut("lane").unwrap().lane = vec!["codex".to_owned()];
    crate::config_live_reload::install(config);
    let listed = models().await;
    for (by, offered) in [(&lane, false), (&unused, false), (&thread, true)] {
        assert_eq!(offers(&listed, by), offered, "{by} in {listed}");
    }
    site.close().await;
}

#[tokio::test]
async fn only_old_files_that_nothing_points_at_are_removed_pg() {
    let root = tempfile::tempdir().unwrap();
    let _root = set_agentdesk_root_for_test(root.path());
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
        kept.push((hash.clone(), root.path().join("artifacts").join(file)));
    }
    let owner = json!({"owner": "coord", "reason": "이관"});
    site.done("PUT", "/projects/doc/stages/land/owner", owner)
        .await;
    let item = json!({
        "id": "fix", "title": "고침", "priority": "1", "input": {"picture": kept[2].0},
        "acceptance": [{"id": "done", "text": "된다"}]});
    site.done("POST", "/projects/doc/items", item).await;
    let start = json!({"stage": "land"});
    let run = site
        .done("POST", "/projects/doc/items/fix/runs", start)
        .await;
    let revision = site.get("/projects/doc/items/fix").await["item"]["revision"].take();
    let changed = json!({"expected_revision": revision, "input": {"picture": kept[1].0}});
    site.done("PATCH", "/projects/doc/items/fix", changed).await;
    let path = format!(
        "/project-runs/{}/result",
        run["run"]["id"].as_str().unwrap()
    );
    let report = json!({"report": {"status": "ok", "outputs": {"pr": kept[0].0}}});
    site.done("POST", &path, report).await;
    let logs = root.path().join("project-runs");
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

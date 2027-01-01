use super::world::{Turn, World, decision, thread};
use super::*;
use crate::db::decisions::requests::{
    PublicationOutcome, begin_publication, load, settle_publication,
};
use crate::db::projects::{events, pipelines};
use crate::db::user_sessions::{self, Secret};
use crate::server::routes::{
    decision_inbox,
    request_actor::{DashboardState, OriginRule},
};
use uuid::Uuid;

const PIPE: &str = "/projects/code/pipeline";
const BRIEF: &str = "/stages/0/run/brief";
const GATE: &str = "/stages/1/pass/0/value";

async fn setup(numeric: bool, approval: bool) -> World {
    let world = World::open().await;
    setup_with_writers(&world, numeric, approval, &[]).await;
    world
}

async fn setup_with_writers(world: &World, numeric: bool, approval: bool, others: &[Value]) {
    world.shaped("code",thread(),|body|{
        body["pipeline"]["roles"]["writer"].as_array_mut().unwrap().extend_from_slice(others);
        let stages = body["pipeline"]["stages"].as_array_mut().unwrap();
        stages.truncate(2);
        stages[0]["run"] = json!({"tool":"land"});
        stages[0]["limit"] = json!(8);
        if !numeric {
            stages[1] = json!({"id":"check","name":"설계","judges":"make","criteria":"acceptance",
                "run":{"agent":"writer","brief":"설계가 맞는지 본다"}});
        }
        if approval {
            stages.push(json!({"id":"approve","name":"승인","judges":"make","needs":["check"],
                "run":{"decision":{"ask":"승인할까요?","options":[
                    {"key":"yes","label":"승인","result":"pass"},{"key":"no","label":"반려","result":"fail"}]}}}));
        }
    }).await;
}

async fn tick(world: &World) {
    let engine = tick_engine(world, Some(world.bots()));
    engine.tick(&world.site.config).await.unwrap();
}

async fn attempt(world: &World, id: &str, doc: &str, marks: Value) -> Value {
    let path = format!("/projects/code/items/{id}");
    let mut last = Value::Null;
    for (stage, mut report) in [("make", json!({"outputs":{"doc":doc}})), ("check", marks)] {
        report["status"] = json!("ok");
        let run = world.site.start(&path, stage).await.unwrap();
        last = world.site.settle(&run["id"], report).await;
    }
    last["run"]["id"].take()
}

fn marks(pass: bool) -> Value {
    json!({"criteria":[{"id":"done","pass":pass,"reason":"설계 누락"}]})
}

async fn reviews(world: &World) -> Vec<events::Event> {
    events::list(&world.site.pool, "code", Some("rule_review"), 0)
        .await
        .unwrap()
}

async fn send(world: &World, turn: &Turn, mut report: Value) -> (u16, Value) {
    report["rule_review"] = json!("code");
    let file = world.file("review.json", &report.to_string());
    world
        .cli(&turn.told("run submit").replace("<JSON 파일>", &file))
        .await
}

async fn reply(world: &World, turn: &Turn, changes: Value) -> Value {
    assert_ne!(turn.channel, turn.parent);
    let (status, response) = send(world, turn, json!({"proposals":changes})).await;
    if status == 409 {
        let context = &response["context"];
        assert_eq!(context["reason"], "rule_approval_required", "{response}");
        let (posted, body) = send(world, turn, json!({"decision":rule_options(context)})).await;
        assert_eq!(posted, 200, "{body}");
    } else {
        assert_eq!(status, 200, "{response}");
    }
    tick(world).await;
    response["context"].clone()
}

fn rule_options(context: &Value) -> Value {
    let proposals = context["proposals"].as_array().unwrap();
    let mut spec = decision(proposals.len() + 1);
    for (i, proposal) in proposals.iter().enumerate() {
        spec["options"][i]["key"] = proposal["key"].clone();
    }
    spec["options"][proposals.len()]["key"] = context["keep"].clone();
    spec
}

async fn silent(world: &World) {
    let sql = "SELECT COUNT(*) FROM decision_requests WHERE stage_run_id IS NULL";
    assert_eq!(
        sqlx::query_scalar::<_, i64>(sql)
            .fetch_one(&world.site.pool)
            .await
            .unwrap(),
        0
    );
    let sql = "SELECT COUNT(*) FROM message_outbox WHERE target='channel:4242'
        AND reason_code IS DISTINCT FROM 'project_item'";
    assert_eq!(
        sqlx::query_scalar::<_, i64>(sql)
            .fetch_one(&world.site.pool)
            .await
            .unwrap(),
        0
    );
}

async fn vote(world: &World, id: &str, choice: &str) {
    tick(world).await;
    tick(world).await;
    let run = item_runs(world, "code", id).await.pop().unwrap();
    assert_eq!(run["stage_id"], "approve");
    world.decide(&run, Some(choice)).await;
    tick(world).await;
}

#[tokio::test]
async fn self_rule_counts_distinct_criterion_attempts_pg() {
    let mut world = setup(false, false).await;
    for (id, text) in [("one", "가"), ("two", "나"), ("three", "가")] {
        let item =
            json!({"id":id,"title":"설계","priority":"1","acceptance":[{"id":"done","text":text}]});
        world.site.done("POST", "/projects/code/items", item).await;
        let run = attempt(&world, id, id, marks(false)).await;
        let mut report = marks(false);
        report["status"] = json!("ok");
        assert_eq!(world.site.settle(&run, report).await["accepted"], false);
        tick(&world).await;
        if id != "three" {
            assert!(world.rules.try_recv().is_err());
        }
    }
    let review = world.rules.try_recv().unwrap();
    assert!(review.prompt.contains("가") && review.prompt.contains("done"));
    let groups = reviews(&world).await[0].payload["groups"].take();
    assert_eq!(groups.as_array().unwrap().len(), 1);
    assert_eq!(groups[0]["runs"].as_array().unwrap().len(), 2);
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_review_coalesces_same_criterion_and_restarts_pg() {
    let mut world = setup(false, false).await;
    world.add("code", "design", "11376").await;
    for time in ["09:06", "10:02", "11:18"] {
        attempt(&world, "design", time, marks(false)).await;
        tokio::join!(tick(&world), tick(&world));
        if time == "10:02" {
            let turn = world.rules.try_recv().unwrap();
            assert_eq!((turn.parent, turn.provider.as_str()), (4242, "claude"));
            assert_ne!(turn.channel, turn.parent);
            assert!(turn.prompt.contains("설계 누락"));
            reply(&world, &turn, json!([])).await;
            silent(&world).await;
        }
    }
    assert!(world.rules.try_recv().is_err());
    assert_eq!(reviews(&world).await.len(), 1);
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_review_finished_project_dedupes_done_seq_pg() {
    let mut world = setup(true, false).await;
    world.add("code", "a", "a").await;
    attempt(&world, "a", "a", json!({"measures":{"score":4}})).await;
    tick(&world).await;
    tick(&world).await;
    let completions = || events::list(&world.site.pool, "code", Some("project_done"), 0);
    let done = completions().await.unwrap();
    assert_eq!(done.len(), 1);
    assert!(reviews(&world).await.is_empty());
    assert!(world.rules.is_empty());

    world.add("code", "b", "b").await;
    let failed = attempt(&world, "b", "b", json!({"measures":{"score":0}})).await;
    tick(&world).await;
    let turn = world.rules.try_recv().unwrap();
    let all = reviews(&world).await;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].payload["done"], done[0].seq);
    assert_eq!(all[0].payload["groups"][0]["runs"][0]["id"], failed);
    reply(&world, &turn, json!([])).await;

    attempt(&world, "b", "revised", json!({"measures":{"score":4}})).await;
    tick(&world).await;
    tick(&world).await;
    assert_eq!(completions().await.unwrap().len(), 2);
    assert_eq!(reviews(&world).await.len(), 1);
    assert!(world.rules.is_empty());
    world.site.close().await;
}

async fn failed() -> (World, Turn) {
    let mut world = setup(true, false).await;
    world.add("code", "one", "첫째").await;
    for doc in ["a", "b"] {
        attempt(&world, "one", doc, json!({"measures":{"score":0}})).await;
    }
    tick(&world).await;
    let turn = world.rules.try_recv().unwrap();
    (world, turn)
}

#[tokio::test]
async fn self_rule_save_refuses_weakened_gate_or_missing_owner_approval_pg() {
    let (world, turn) = failed().await;
    let changes = json!([{"path":GATE,"value":0,"reason":"낮춤"},{"path":GATE,"value":2,"reason":"표본 없음"}]);
    let mut def = world.site.get(PIPE).await["pipeline"]["definition"].take();
    def["stages"][1]["pass"][0]["value"] = json!(0);
    let save = json!({"expected_revision":1,"reason":"승인","definition":def});
    world
        .site
        .send("PUT", PIPE, save.clone())
        .await
        .refused(409, "rule_approval_required");
    reply(&world, &turn, changes).await;
    world
        .site
        .send("PUT", PIPE, save)
        .await
        .refused(409, "rule_approval_required");
    assert_eq!(world.site.get(PIPE).await["pipeline"]["revision"], 1);
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_leaves_shared_stages_to_their_origin_pg() {
    let mut world = setup(false, false).await;
    let mut definition = world.site.now("code").await["definition"].take();
    world.site.made("origin", &definition).await;
    definition["stages"][1] = json!({"use": {"project": "origin", "revision": 1, "name": "검사 묶음",
        "stages": ["check"], "bind": {"make": "make"}}});
    world.site.put("code", 1, &definition, &[]).await;
    let before = world.site.now("code").await;
    world.add("code", "one", "첫째").await;
    for doc in ["a", "b"] {
        attempt(&world, "one", doc, marks(false)).await;
    }
    tick(&world).await;
    let turn = world.rules.try_recv().unwrap();
    let changes = json!([{"path":"/stages/1/run/brief","value":"새 설명","reason":"설명 보충"},
        {"path":"/stages/1","value":null,"reason":"검사 삭제"},
        {"path":"/stages/0/limit","value":9,"reason":"더 시도"}]);
    let (status, body) = send(&world, &turn, json!({"proposals":changes})).await;
    assert_eq!(status, 409, "{body}");
    let left = body["context"]["proposals"].as_array().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["path"], "/stages/0/limit");
    let pool = &world.site.pool;
    let declined = events::list(pool, "code", Some("rule_declined"), 0)
        .await
        .unwrap();
    assert_eq!(declined.len(), 2);
    for (event, why) in declined.iter().zip(["설명 보충", "검사 삭제"]) {
        assert_eq!(event.payload["shared"]["project"], "origin");
        assert_eq!(event.payload["shared"]["stages"], json!(["check"]));
        let reason = event.payload["reason"].as_str().unwrap();
        assert!(
            reason.contains("원본(origin)에서 고치거나") && reason.contains(why),
            "{reason}"
        );
    }
    for kind in ["eval_asked", "rule_trial"] {
        assert!(
            events::list(pool, "code", Some(kind), 0)
                .await
                .unwrap()
                .is_empty()
        );
    }
    silent(&world).await;
    assert_eq!(world.site.now("code").await, before);
    world.site.close().await;
}

async fn mixed() -> (World, Value) {
    let mut world = setup(true, true).await;
    for (id, score, choice) in [("bad", 1, "no"), ("good", 3, "yes")] {
        world.add("code", id, id).await;
        attempt(&world, id, id, json!({"measures":{"score":score}})).await;
        vote(&world, id, choice).await;
    }
    let turn = world.rules.try_recv().unwrap();
    let before = world.site.get(PIPE).await["pipeline"].take();
    let context = reply(
        &world,
        &turn,
        json!([{"path":GATE,"value":4,"reason":"정상 통과도 차단"},
                {"path":"/stages/2","value":null,"reason":"승인 삭제"},
                {"path":GATE,"value":2,"reason":"반려 차단"}]),
    )
    .await;
    let left = context["proposals"].as_array().unwrap();
    assert_eq!(left.len(), 2);
    assert_eq!(left[0]["path"], GATE);
    assert_eq!(left[0]["before"], 2);
    assert_eq!(left[1]["path"], "/stages/2");
    (world, before)
}

#[tokio::test]
async fn self_rule_save_rejects_stale_revision_and_preserves_pins_pg() {
    {
        let (world, before) = mixed().await;
        let after = world.site.get(PIPE).await["pipeline"].take();
        assert_eq!(after["revision"], 2);
        assert!(after["reason"].as_str().unwrap().contains("반려 차단"));
        assert_eq!(after["definition"].pointer(GATE), Some(&json!(2)));
        assert_eq!(
            after["definition"]["stages"][2],
            before["definition"]["stages"][2]
        );
        let saves = events::list(&world.site.pool, "code", Some("pipeline_saved"), 0)
            .await
            .unwrap();
        assert_eq!(saves.last().unwrap().payload["reason"], after["reason"]);
        assert_eq!(
            item_runs(&world, "code", "bad").await[0]["pipeline_revision_id"],
            before["id"]
        );
        world.site.close().await;
    }
    let (other, late) = failed().await;
    let definition = other.site.get(PIPE).await["pipeline"]["definition"].take();
    pipelines::save(
        &other.site.pool,
        "code",
        (1, false),
        &pipelines::Expanded::plain(definition),
        "main",
        "수동",
        &other.site.config.workspaces,
    )
    .await
    .unwrap();
    let (status, reply) = send(
        &other,
        &late,
        json!({"proposals":[{"path":GATE,"value":0,"reason":"늦음"}]}),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(reply["context"]["reason"], "pipeline_revision_conflict");
    assert_eq!(other.site.get(PIPE).await["pipeline"]["revision"], 2);
    other.site.close().await;
}

#[tokio::test]
async fn self_rule_unsaved_proposals_ask_once_per_review_pg() {
    let (world, turn) = failed().await;
    let proposed = json!({"proposals":[{"path":GATE,"value":0,"reason":"낮춤","brief":true}]});
    let (status, body) = send(&world, &turn, proposed).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["context"]["reason"], "rule_approval_required");
    let mut spec = rule_options(&body["context"]);
    spec["what"] = json!("통과 문턱을 바꿀까요?");
    spec["state"] = json!("두 번 멈췄어요.");
    spec["recommend"] = json!("유지를 권합니다.");
    spec["options"][0]["label"] = json!("기준 완화");
    spec["options"][0]["effect"] = json!("점수가 없어도 통과합니다.");
    spec["options"][1]["label"] = json!("기준 유지");
    spec["options"][1]["effect"] = json!("기존 기준을 지킵니다.");
    spec["options"].as_array_mut().unwrap().swap(0, 1);
    let mut missing = spec.clone();
    missing["options"][1]["effect"] = Value::Null;
    let (status, error) = send(&world, &turn, json!({"decision":missing})).await;
    assert_eq!(status, 422);
    assert!(error.to_string().contains("effect"));
    silent(&world).await;
    for _ in 0..3 {
        let (status, reply) = send(&world, &turn, json!({"decision":spec,"chosen":0})).await;
        assert_eq!(status, 200, "{reply}");
        tick(&world).await;
    }
    let pool = &world.site.pool;
    let id = question(pool).await;
    let request = load(pool, id).await.unwrap().unwrap();
    assert_eq!(
        request.context,
        "통과 문턱을 바꿀까요?\n두 번 멈췄어요.\n다음 작업에 필요합니다.\n유지를 권합니다."
    );
    assert_eq!(request.options[0].label, "기준 유지");
    assert_eq!(request.options[1].label, "기준 완화");
    assert_eq!(request.options[1].detail, "점수가 없어도 통과합니다.");
    world.leave(&turn).await;
    tick(&world).await;
    assert_eq!(world.site.get(PIPE).await["pipeline"]["revision"], 1);
    select_as_owner(pool, id, 2).await;
    assert!(load(pool, id).await.unwrap().unwrap().conclusion.is_none());
    tick(&world).await;
    let saved = world.site.get(PIPE).await["pipeline"].take();
    assert_eq!(saved["definition"].pointer(GATE), Some(&json!(0)));
    assert_eq!(saved["revision"], 2);
    tick(&world).await;
    world.assert_result(id, "저장").await;
    world.site.close().await;
}

async fn question(pool: &sqlx::PgPool) -> Uuid {
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT request_id FROM decision_requests WHERE stage_run_id IS NULL")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(ids.len(), 1);
    ids[0]
}

async fn publish(pool: &sqlx::PgPool, id: Uuid) {
    assert!(begin_publication(pool, id, 1, 1, 1, &[]).await.unwrap());
    let posted = PublicationOutcome::Disabled {
        thread_id: id.as_u64_pair().1,
        message_id: id.as_u64_pair().0,
    };
    assert!(settle_publication(pool, id, posted).await.unwrap());
}

async fn select_as_owner(pool: &sqlx::PgPool, id: Uuid, ordinal: usize) {
    publish(pool, id).await;
    let dashboard = DashboardState::new(Some(pool.clone()), Some(1));
    let choose = Router::new()
        .route("/{id}", axum::routing::post(decision_inbox::select))
        .with_state(dashboard)
        .layer(axum::Extension(OriginRule::new(|_| {
            Some("https://example.test".into())
        })));
    let select = async |name: &str, value: &str| {
        let req = Request::post(format!("/{id}"))
            .header(name, value)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"option_ordinal":ordinal}).to_string()))
            .unwrap();
        choose.clone().oneshot(req).await.unwrap().status()
    };
    assert_eq!(
        select("x-agent-id", "lab-agent").await,
        StatusCode::FORBIDDEN
    );
    let [browser, button, session] = std::array::from_fn(|_| Secret::generate());
    let user_sessions::Opened::Created(pairing) =
        user_sessions::open_pairing(pool, 1, None, None, &browser.hash, "review")
            .await
            .unwrap()
    else {
        panic!("fixture pairing was not opened");
    };
    let claimed = user_sessions::claim_dm(
        pool,
        user_sessions::PairingFor::Browser,
        pairing.pairing_id,
        1,
        &button.hash,
    );
    assert!(claimed.await.unwrap().is_some());
    user_sessions::press(
        pool,
        user_sessions::PairingFor::Browser,
        &button.hash,
        1,
        true,
    )
    .await
    .unwrap();
    user_sessions::redeem(
        pool,
        (pairing.pairing_id, &browser.hash),
        1,
        (&session.hash, true),
    )
    .await
    .unwrap();
    let cookie = format!("adk_user_session={}", session.token);
    assert_eq!(select("cookie", &cookie).await, StatusCode::CREATED);
}

async fn failed_brief() -> (World, Turn) {
    let mut world = setup(false, false).await;
    world.add("code", "one", "첫째").await;
    for doc in ["a", "b"] {
        attempt(&world, "one", doc, marks(false)).await;
    }
    tick(&world).await;
    let turn = world.rules.try_recv().unwrap();
    (world, turn)
}

async fn compare_brief(world: &mut World, samples: usize) -> Vec<String> {
    let turn = world.rules.try_recv().unwrap();
    let edit =
        json!([{"path":"/stages/1/run/brief","value":"빠진 조건을 확인한다","reason":"누락"}]);
    reply(world, &turn, edit).await;
    let asked = events::list(&world.site.pool, "code", Some("eval_asked"), 0)
        .await
        .unwrap();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].payload["samples"], samples);
    let mut docs = Vec::new();
    for _ in 0..samples {
        tick(world).await;
        let trial = world.turn().await;
        let work = world.work(&trial).await;
        let doc = work["inputs"]["make"]["doc"]["value"].as_str().unwrap();
        docs.push(doc.to_owned());
        let mut report = marks(doc != "bad");
        report["status"] = json!("ok");
        world.report(&trial, report).await;
        tick(world).await;
        let results = events::list(&world.site.pool, "code", Some("rule_evaluated"), 0)
            .await
            .unwrap();
        if let Some(result) = results.first() {
            assert_eq!(result.payload["unanswered"], 0, "{:?}", result.payload);
            break;
        }
    }
    assert_eq!(world.site.get(PIPE).await["pipeline"]["revision"], 2);
    let history = world.site.get(&format!("{PIPE}/revisions")).await;
    let why = history["revisions"][0]["reason"].as_str().unwrap();
    assert!(why.contains(&format!("{samples}건 비교")), "{why}");
    docs.sort();
    docs
}

#[tokio::test]
async fn self_rule_brief_samples_one_judge_from_long_mixed_history_pg() {
    let mut other = thread();
    other["level"] = json!("top");
    let mut world = World::open().await;
    setup_with_writers(&world, false, true, &[other]).await;
    for id in ["bad", "a", "b", "c", "d", "e", "f", "g", "h"] {
        world.add("code", id, id).await;
        attempt(&world, id, id, marks(true)).await;
        vote(&world, id, if id == "bad" { "no" } else { "yes" }).await;
    }
    let item = json!({"id":"other","title":"other","priority":"1","level":"top",
        "acceptance":[{"id":"done","text":"된다"}]});
    world.site.done("POST", "/projects/code/items", item).await;
    attempt(&world, "other", "other", marks(true)).await;
    vote(&world, "other", "yes").await;
    let docs = compare_brief(&mut world, 8).await;
    assert_eq!(docs, ["b", "bad", "c", "d", "e", "f", "g", "h"]);
    world.site.close().await;
}

async fn compare_with_one_seat(mut world: World) {
    let other = json!({"agent":"lab-agent","provider":"codex"});
    world.channels(json!({"codex":"4343"})).await;
    setup_with_writers(&world, false, true, &[other]).await;
    for (id, choice) in [("bad", "no"), ("good", "yes")] {
        world.add("code", id, id).await;
        attempt(&world, id, id, marks(true)).await;
        vote(&world, id, choice).await;
    }
    Arc::make_mut(&mut world.site.config)
        .projects
        .max_agent_runs = 1;
    assert_eq!(compare_brief(&mut world, 2).await, ["bad", "good"]);
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_brief_waits_for_a_free_seat_with_two_judges_pg() {
    compare_with_one_seat(World::open().await).await;
}

#[tokio::test]
async fn self_rule_brief_waits_for_a_seat_while_another_judge_is_paused_pg() {
    let world = World::with(|source| {
        source["projects"]["paused_providers"] = json!(["codex"]);
    })
    .await;
    compare_with_one_seat(world).await;
}

#[tokio::test]
async fn self_rule_brief_saves_history_without_asking_and_can_be_restored_pg() {
    let mut world = setup(false, true).await;
    for (id, choice) in [("bad", "no"), ("good", "yes")] {
        world.add("code", id, id).await;
        attempt(&world, id, id, marks(true)).await;
        vote(&world, id, choice).await;
    }
    let turn = world.rules.try_recv().unwrap();
    let path = "/stages/1/run/brief";
    let after = "설계에서 빠진 조건을 하나씩 확인한다";
    let reason = "설계 누락을 놓쳤습니다";
    let loss = "모두 반려한다";
    let incomplete = "판정할 수 없으면 질문한다";
    reply(
        &world,
        &turn,
        json!([{"path":path,"value":loss,"reason":"과잉 반려"},
               {"path":path,"value":incomplete,"reason":"판정 보류"},
               {"path":path,"value":after,"reason":reason}]),
    )
    .await;
    assert_eq!(world.site.get(PIPE).await["pipeline"]["revision"], 1);
    let mut docs = Vec::new();
    for _ in 0..6 {
        tick(&world).await;
        tick(&world).await;
        let trial = world.turn().await;
        let work = world.work(&trial).await;
        let brief = &work["stage"]["brief"];
        let doc = work["inputs"]["make"]["doc"]["value"].as_str().unwrap();
        if brief == incomplete {
            let ask = json!({"status":"needs_decision","question":"진행할까요?",
                "options":[{"key":"a","label":"진행","detail":"진행합니다"},
                           {"key":"b","label":"중단","detail":"중단합니다"}]});
            world.report(&trial, ask).await;
        } else {
            if brief == after {
                docs.push(doc.to_owned());
            } else {
                assert_eq!(brief, loss);
            }
            let mut report = marks(brief == after && doc == "good");
            report["status"] = json!("ok");
            world.report(&trial, report).await;
        }
    }
    docs.sort();
    assert_eq!(docs, ["bad", "good"]);
    tick(&world).await;
    silent(&world).await;
    let saved = world.site.get(PIPE).await["pipeline"].take();
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["definition"].pointer(path), Some(&json!(after)));
    let history = world.site.get(&format!("{PIPE}/revisions")).await;
    let why = history["revisions"][0]["reason"].as_str().unwrap();
    let declined = history["revisions"][1]["reason"].as_str().unwrap();
    let loss = declined
        .lines()
        .find(|line| line.contains("과잉 반려"))
        .unwrap();
    assert!(
        loss.contains("2건 비교") && loss.contains("정상 통과 손실 1건"),
        "{loss}"
    );
    assert!(declined.contains("비교하지 못함 · 판정 보류"), "{declined}");
    let before =
        world.site.get(&format!("{PIPE}/revisions/1")).await["pipeline"]["definition"].take();
    for fact in [
        "2건 비교",
        "잘못된 통과 1건 차단",
        "정상 통과 손실 0건",
        reason,
    ] {
        assert!(why.contains(fact), "{why}");
    }
    let restored = world
        .site
        .send(
            "PUT",
            PIPE,
            json!({"expected_revision":2,"reason":"되돌리기","definition":before}),
        )
        .await;
    assert_eq!(restored.status, StatusCode::OK, "{}", restored.json());
    assert_eq!(restored.json()["revision"], 3);
    assert_eq!(world.site.get(PIPE).await["pipeline"]["definition"], before);
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_auto_save_asks_remaining_on_new_revision_pg() {
    let (world, before) = mixed().await;
    let pool = &world.site.pool;
    let id = question(pool).await;
    let auto = world.site.get(PIPE).await["pipeline"].take();
    assert_eq!(auto["revision"], 2);
    assert_eq!(auto["definition"].pointer(GATE), Some(&json!(2)));
    assert_eq!(load(pool, id).await.unwrap().unwrap().options.len(), 3);
    select_as_owner(pool, id, 1).await;
    tick(&world).await;
    let saved = world.site.get(PIPE).await["pipeline"].take();
    assert_eq!(saved["revision"], 3);
    assert_eq!(saved["definition"].pointer(GATE), Some(&json!(4)));
    assert_eq!(
        saved["definition"]["stages"][2],
        before["definition"]["stages"][2]
    );
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_keep_releases_agent_save_pg() {
    let (world, turn) = failed().await;
    let proposal = json!({"proposals":[{"path":GATE,"value":0,"reason":"낮춤"}]});
    let (status, body) = send(&world, &turn, proposal).await;
    assert_eq!(status, 409);
    let mut spec = decision(2);
    spec["options"][0]["label"] = json!("기준 유지");
    spec["options"][1]["label"] = json!("기준 완화");
    let submit = async |spec: &Value| send(&world, &turn, json!({"decision":spec})).await;
    assert_eq!(submit(&spec).await.0, 422);
    let context = &body["context"];
    assert_eq!(context["keep"], "keep");
    let key = &context["proposals"][0]["key"];
    assert!(key.is_string());
    spec["options"][0]["key"] = context["keep"].clone();
    for invalid in ["foreign", "keep"] {
        spec["options"][1]["key"] = json!(invalid);
        assert_eq!(submit(&spec).await.0, 422);
    }
    silent(&world).await;
    spec["options"][1]["key"] = key.clone();
    assert_eq!(submit(&spec).await.0, 200);
    let pool = &world.site.pool;
    let request = question(pool).await;
    assert_eq!(
        load(pool, request).await.unwrap().unwrap().options[0]
            .key
            .as_deref(),
        Some("keep")
    );
    select_as_owner(pool, request, 1).await;
    tick(&world).await;
    world.assert_result(request, "유지").await;
    assert_eq!(
        world.site.get(PIPE).await["pipeline"]["definition"].pointer(GATE),
        Some(&json!(1))
    );
    rename(&world).await;
    world.site.close().await;
}

async fn rename(world: &World) {
    let mut def = world.site.get(PIPE).await["pipeline"]["definition"].take();
    def["stages"][1]["name"] = json!("새 이름");
    let save = json!({"expected_revision":1,"reason":"사용자 요청","definition":def});
    assert!(world.site.send("PUT", PIPE, save).await.status.is_success());
}

#[tokio::test]
async fn self_rule_cancelled_turn_refuses_late_submission_and_releases_save_pg() {
    let (world, turn) = failed_brief().await;
    world
        .finish_turn(&turn, crate::db::turns::TerminalOutcome::Cancelled)
        .await;
    let late = json!({"proposals":[{"path":"/stages/1/run/brief","reason":"늦은 답","value":"늦은 수정"}]});
    assert_eq!(send(&world, &turn, late.clone()).await.0, 409);
    tick(&world).await;
    tick(&world).await;
    let (status, _) = send(&world, &turn, late).await;
    assert_eq!(status, 409);
    rename(&world).await;
    silent(&world).await;
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_unposted_proposal_releases_save_when_the_turn_ends_pg() {
    let (world, turn) = failed().await;
    let proposal = json!({"proposals":[{"path":GATE,"value":0,"reason":"낮춤"}]});
    let (status, body) = send(&world, &turn, proposal).await;
    assert_eq!(status, 409);
    let mut spec = rule_options(&body["context"]);
    spec["recommend"] = Value::Null;
    assert_eq!(send(&world, &turn, json!({"decision":spec})).await.0, 422);
    world.leave(&turn).await;
    tick(&world).await;
    tick(&world).await;
    rename(&world).await;
    silent(&world).await;
    world.site.close().await;
}

async fn running(review: bool) -> (World, Turn) {
    let mut world = World::open().await;
    world
        .shaped("code", world::thread(), |body| {
            let stages = body["pipeline"]["stages"].as_array_mut().unwrap();
            stages.truncate(2);
            stages[0]["limit"] = json!(8);
        })
        .await;
    world.add("code", "one", "첫째").await;
    if review {
        for doc in ["a", "b"] {
            attempt(&world, "one", doc, json!({"measures":{"score":0}})).await;
        }
    }
    tick(&world).await;
    tick(&world).await;
    let work = world.turn().await;
    (world, work)
}

#[tokio::test]
async fn self_rule_brief_submitted_while_work_runs_is_saved_after_it_ends_pg() {
    let (mut world, work) = running(true).await;
    let turn = world.rules.try_recv().unwrap();
    let value = "빠진 조건을 확인한다";
    let before = world.site.get(PIPE).await["pipeline"].take();
    let edit = json!({"proposals":[{"path":BRIEF,"value":value,"reason":"누락"}]});
    let (status, response) = send(&world, &turn, edit).await;
    world.leave(&turn).await;
    tick(&world).await;
    assert_eq!(world.site.get(PIPE).await["pipeline"]["revision"], 1);
    world.write(&work).await;
    tick(&world).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(world.site.get(PIPE).await["pipeline"], before);
    let history = world.site.get(&format!("{PIPE}/revisions")).await;
    let why = history["revisions"][0]["reason"].as_str().unwrap();
    assert!(
        why.contains("비교하지 못함") && why.contains("누락"),
        "{why}"
    );
    silent(&world).await;
    world.site.close().await;
}

async fn submit_commit(world: &World, item: &str) -> (String, Value) {
    let path = format!("/projects/code/items/{item}");
    let run = world.site.start(&path, "make").await.unwrap();
    let trace = format!("/project-runs/{}", run["id"].as_str().unwrap());
    let mut result = world::built();
    result["outputs"]["commit"] = json!(format!("{:040x}", run["attempt"].as_u64().unwrap()));
    world.site.settle(&run["id"], result).await;
    let check = world.site.start(&path, "check").await.unwrap();
    (trace, check["id"].clone())
}

async fn implementation(world: &World, item: &str, score: i32, lint: i32) -> String {
    let (trace, check) = submit_commit(world, item).await;
    let report = json!({"status":"ok","measures":{"score":score,"lint":lint}});
    world.site.settle(&check, report).await;
    trace
}

async fn trial_project(acceptance: bool) -> World {
    let world = World::with(|s| {
        s["workspaces"]["lab"]["tools"]["check"]["measures"] = json!(["score", "lint"]);
    })
    .await;
    if acceptance {
        world.channels(json!({"codex":"4343"})).await;
    }
    world
        .shaped("code", thread(), |body| {
            world::commits(body);
            if acceptance {
                body["pipeline"]["roles"]["reviewer"] = json!([world::codex()]);
            }
            let stages = body["pipeline"]["stages"].as_array_mut().unwrap();
            stages.truncate(2);
            stages[0]["limit"] = json!(8);
            if acceptance {
                stages[1] = json!({"id":"check","name":"검사","judges":"make","criteria":"acceptance",
                    "run":{"agent":"reviewer","brief":"완료 기준을 확인한다"}});
            } else {
                let lint = json!({"measure":"lint","op":">=","value":1});
                stages[1]["pass"].as_array_mut().unwrap().push(lint);
            }
        })
        .await;
    world
}

#[tokio::test]
async fn self_rule_trial_skips_per_item_acceptance_pg() {
    let mut world = trial_project(true).await;
    world.add("code", "one", "첫 일감").await;
    for pass in [false, false, true] {
        let (_, check) = submit_commit(&world, "one").await;
        let mut report = marks(pass);
        report["status"] = json!("ok");
        world.site.settle(&check, report).await;
    }
    tick(&world).await;
    let review = world.rules.try_recv().unwrap();
    reply(
        &world,
        &review,
        json!([{"path":BRIEF,"value":"후보","reason":"첫 일감 누락"}]),
    )
    .await;
    let item = json!({"id":"two","title":"다음 일감","priority":"1","acceptance":[{"id":"done","text":"다른 문장"}]});
    world.site.done("POST", "/projects/code/items", item).await;
    let (trace, _) = submit_commit(&world, "two").await;
    let actual = world.site.get(&trace).await["work"]["stage"]["brief"].take();
    let current = world.site.get(PIPE).await["pipeline"]["definition"].take();
    assert_eq!(current.pointer(BRIEF), Some(&actual));
    let why = world.site.get(&format!("{PIPE}/revisions")).await["revisions"][0]["reason"].take();
    assert!(why.as_str().unwrap().contains("비교하지 못함"), "{why}");
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_trial_honors_a_selection_before_or_after_promotion_pg() {
    for promoted in [false, true] {
        let mut world = trial_project(false).await;
        world.add("code", "one", "첫 일감").await;
        for score in [0, 0, 1] {
            implementation(&world, "one", score, 1).await;
        }
        tick(&world).await;
        let review = world.rules.try_recv().unwrap();
        let original = world.site.get(PIPE).await["pipeline"]["definition"].take();
        reply(
            &world,
            &review,
            json!([
                {"path":BRIEF,"value":"후보","reason":"점수 미달","group":0},
                {"path":GATE,"value":0,"reason":"문턱 조정"}
            ]),
        )
        .await;
        let pool = &world.site.pool;
        let request = question(pool).await;
        let revisions = format!("{PIPE}/revisions");
        let why = world.site.get(&revisions).await["revisions"][0]["reason"].take();
        assert!(why.as_str().unwrap().contains("0/3"), "{why}");
        if promoted {
            for id in ["two", "three", "four"] {
                world.add("code", id, id).await;
                implementation(&world, id, 1, 1).await;
            }
            world.add("code", "busy", "진행 중").await;
            let busy = world
                .site
                .start("/projects/code/items/busy", "make")
                .await
                .unwrap();
            world
                .site
                .settle(&busy["id"], world::pending(Value::Null))
                .await;
            tick(&world).await;
            let saved = world.site.get(PIPE).await["pipeline"]["definition"].take();
            assert_eq!(saved.pointer(BRIEF), Some(&json!("후보")));
            assert_eq!(saved.pointer(GATE), Some(&json!(1)));
            world.site.settle(&busy["id"], world::built()).await;
        }
        select_as_owner(pool, request, 1).await;
        tick(&world).await;
        let saved = world.site.get(PIPE).await["pipeline"]["definition"].take();
        assert_eq!(saved.pointer(GATE), Some(&json!(0)));
        world.assert_result(request, "저장").await;
        if promoted {
            assert_eq!(saved.pointer(BRIEF), Some(&json!("후보")));
        } else {
            assert_eq!(saved.pointer(BRIEF), original.pointer(BRIEF));
            let why = world.site.get(&revisions).await["revisions"][1]["reason"].take();
            assert!(why.as_str().unwrap().contains("시험 종료"), "{why}");
        }
        world.site.close().await;
    }
}

#[tokio::test]
async fn self_rule_trials_promote_clean_implementations_and_drop_a_recurrence_pg() {
    let mut world = trial_project(false).await;
    let history = format!("{PIPE}/revisions");
    for (seed, candidate) in [
        ("before", "점수를 먼저 확인한다"),
        ("again", "검사 결과도 적는다"),
    ] {
        world.add("code", seed, seed).await;
        implementation(&world, seed, 0, 1).await;
        implementation(&world, seed, 0, 1).await;
        let (old, check) = submit_commit(&world, seed).await;
        tick(&world).await;
        let review = world.rules.try_recv().unwrap();
        let before = world.site.get(PIPE).await["pipeline"].take();
        for group in [json!([0]), json!("0"), json!(9)] {
            let edit = json!([{"path":BRIEF,"value":candidate,"reason":"점수 미달","group":group}]);
            let (status, body) = send(&world, &review, json!({"proposals":edit})).await;
            assert_eq!(status, 422, "{body}");
            assert_eq!(body["context"]["reason"], "invalid_group", "{body}");
        }
        reply(
            &world,
            &review,
            json!([
                {"path":BRIEF,"value":candidate,"reason":"점수 미달","group":0},
                {"path":BRIEF,"value":"두 번째 설명","reason":"중복"}
            ]),
        )
        .await;
        let brief = async |path: &str| world.site.get(path).await["work"]["stage"]["brief"].take();
        let original = before["definition"].pointer(BRIEF);
        assert_eq!(Some(&brief(&old).await), original);
        let late = json!({"status":"ok","measures":{"score":0,"lint":1}});
        world.site.settle(&check, late).await;
        let retry = implementation(&world, seed, 1, 1).await;
        assert_eq!(brief(&retry).await, brief(&old).await);
        if seed == "before" {
            world.add("code", "other", "다른 기준").await;
            let trace = implementation(&world, "other", 1, 0).await;
            assert_eq!(brief(&trace).await, candidate);
            let cancel = json!({"action":"cancel","reason":"범위 변경"});
            world
                .site
                .done("POST", "/projects/code/items/other/actions", cancel)
                .await;
            for (n, id) in ["one", "two", "three"].into_iter().enumerate() {
                tick(&world).await;
                assert_eq!(world.site.get(PIPE).await["pipeline"], before);
                let why = world.site.get(&history).await["revisions"][0]["reason"].take();
                assert!(why.as_str().unwrap().contains(&format!("{n}/3")), "{why}");
                world.add("code", id, id).await;
                let trace = implementation(&world, id, 1, 1).await;
                assert_eq!(brief(&trace).await, candidate);
            }
            tick(&world).await;
            let saved = world.site.get(PIPE).await["pipeline"].take();
            assert_eq!(saved["revision"], 2);
            assert_eq!(saved["definition"].pointer(BRIEF), Some(&json!(candidate)));
        } else {
            world.add("code", "repeat", "같은 기준").await;
            let trace = implementation(&world, "repeat", 0, 1).await;
            tick(&world).await;
            assert_eq!(world.site.get(PIPE).await["pipeline"], before);
            let why = world.site.get(&history).await["revisions"][0]["reason"].take();
            assert!(why.as_str().unwrap().contains("재발로 폐기"), "{why}");
            assert_eq!(brief(&trace).await, candidate);
            let retry = implementation(&world, "repeat", 1, 1).await;
            assert_eq!(brief(&retry).await, candidate);
            world.add("code", "after", "다음 일감").await;
            let next = implementation(&world, "after", 0, 1).await;
            assert_eq!(Some(&brief(&next).await), original);
            tick(&world).await;
            assert!(world.rules.is_empty());
            implementation(&world, "after", 0, 1).await;
            tick(&world).await;
            let review = world.rules.try_recv().unwrap();
            assert!(review.prompt.contains("after"));
        }
    }
    world.site.close().await;
}

async fn pending_question(world: &World, path: &str, value: Value) -> Uuid {
    use crate::services::chat::decisions;
    let pool = &world.site.pool;
    let review = format!("project-rule:{}", Uuid::new_v4());
    let actor = "lab-agent";
    let ask = serde_json::from_value(json!({
        "agent_id":actor,"record_only":true,"ref":review,"title":"설명 수정",
        "options":[{"label":"수정"},{"label":"유지"}]
    }))
    .unwrap();
    let owner = crate::domain::pipeline::digest(&Uuid::new_v4());
    let (id, _, _) = decisions::store(pool, &ask, (4242, 4242), &owner)
        .await
        .unwrap();
    let legacy = json!({"review":review,"revision":1,"request":id,
        "proposals":[{"path":path,"value":value,"reason":"확인 범위 명시"}]});
    let mut conn = pool.acquire().await.unwrap();
    let project = crate::db::projects::find(&mut conn, "code").await.unwrap();
    events::record(&mut conn, project.at(), "rule_answer", actor, legacy)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn self_rule_keyless_selection_saves_the_chosen_proposal_pg() {
    let world = setup(true, false).await;
    let pool = &world.site.pool;
    let id = pending_question(&world, GATE, json!(0)).await;
    select_as_owner(pool, id, 1).await;
    tick(&world).await;
    let saved = world.site.get(PIPE).await["pipeline"].take();
    assert_eq!(saved["revision"], 2);
    assert_eq!(saved["definition"].pointer(GATE), Some(&json!(0)));
    world.site.close().await;
}

#[tokio::test]
async fn failed_rule_publication_closes_and_records_the_review_once_pg() {
    let world = World::open().await;
    world.project("code", thread()).await;
    let pool = &world.site.pool;
    let id = pending_question(&world, BRIEF, json!("설계 누락을 확인한다")).await;
    assert!(begin_publication(pool, id, 1, 1, 1, &[]).await.unwrap());
    let rejected = PublicationOutcome::Rejected("forbidden");
    assert!(settle_publication(pool, id, rejected).await.unwrap());
    tick(&world).await;
    tick(&world).await;
    assert!(load(pool, id).await.unwrap().unwrap().closed_at.is_some());
    let recorded = events::list(pool, "code", Some("rule_selected"), 0)
        .await
        .unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].payload["request"], json!(id));
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_startup_applies_and_closes_an_unanswered_brief_once_pg() {
    let (world, work) = running(false).await;
    let pool = &world.site.pool;
    let value = "설계 누락을 확인한다";
    let id = pending_question(&world, BRIEF, json!(value)).await;
    publish(pool, id).await;
    tick(&world).await;
    assert_eq!(world.site.get(PIPE).await["pipeline"]["revision"], 1);
    world.write(&work).await;
    tick(&world).await;
    tick(&world).await;
    let saved = world.site.get(PIPE).await["pipeline"].take();
    assert_eq!(saved["revision"], 1);
    assert_ne!(saved["definition"].pointer(BRIEF), Some(&json!(value)));
    let closed = load(pool, id).await.unwrap().unwrap();
    let why = closed.conclusion.unwrap();
    assert!(why.contains("설명"));
    let messages: Vec<String> =
        sqlx::query_scalar("SELECT content FROM message_outbox WHERE target=$1")
            .bind(format!("decision:{id}"))
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains(&why));
    world.site.close().await;
}

async fn deliver_goal(world: &mut World) -> Turn {
    tick(world).await;
    world.turn().await
}

#[tokio::test]
async fn goal_shortfall_is_measured_reviewed_and_asked_once_across_restart_pg() {
    async fn advance(world: &World) {
        tick(world).await;
        let (_, calls) = world.runner().round(&world.site.config).await.unwrap();
        for call in calls {
            call.await.unwrap();
        }
    }
    let mut world = World::open().await;
    world.channels(json!({"codex":"4343"})).await;
    world
        .shaped("code", world::headless(), |body| {
            body["pipeline"]["stages"]
                .as_array_mut()
                .unwrap()
                .truncate(2);
        })
        .await;
    let goal = |value| json!({"id":"quality","text":"완성도","stage":"check","measure":"score","op":">=","value":value});
    let change = |rev, n| json!({"expected_revision":rev,"goals":[goal(n)]});
    let answer = |choice: &str| json!({"goal_review":"code","goals":[{"id":"quality","choice":choice,"reason":"시안에서 한 가지 기준만 확인했어요."}]});
    let path = "/projects/code";
    world.add("code", "a", "첫 시안").await;
    let registered = world.site.send("PATCH", path, change(1, 2)).await;
    for _ in 0..3 {
        advance(&world).await;
    }
    let pool = world.site.pool.clone();
    let completions = || events::list(&pool, "code", Some("project_done"), 0);
    assert!(
        completions().await.unwrap().is_empty(),
        "project_done before the goal was met"
    );
    assert_eq!(registered.status, StatusCode::OK, "{}", registered.json());
    let start = deliver_goal(&mut world).await;
    world.report(&start, answer("ok")).await;
    let refused = world.site.send("PATCH", path, change(2, 1)).await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert_eq!(refused.json()["context"]["reason"], "goal_owner_required");
    for (n, item) in ["b", "c", "d"].into_iter().enumerate() {
        for _ in 0..5 {
            advance(&world).await;
        }
        let turn = deliver_goal(&mut world).await;
        let measures = events::list(&world.site.pool, "code", Some("goal_measured"), 0)
            .await
            .unwrap();
        assert_eq!(measures.len(), n + 1);
        assert_eq!(measures[n].payload["measured"], 1);
        assert!(completions().await.unwrap().is_empty());
        let more = answer("more");
        if n == 0 {
            assert_eq!(
                world.submit(&turn, &more).await.1["context"]["reason"],
                "goal_item_required"
            );
            let input =
                json!({"id":item,"title":"다음 시안","acceptance":[{"id":"done","text":"된다"}]});
            let draft = world.site.done("POST", "/projects/code/items", input).await;
            let (status, reply) = world.submit(&turn, &more).await;
            assert_eq!(status, 422, "{reply}");
            assert_eq!(reply["context"]["reason"], "goal_item_required");
            let patch = json!({"expected_revision":draft["item"]["revision"],"priority":"1"});
            world
                .site
                .done("PATCH", &format!("{path}/items/{item}"), patch)
                .await;
        } else {
            world.add("code", item, "다음 시안").await;
        }
        if n < 2 {
            world.report(&turn, more).await;
            continue;
        }
        let (status, reply) = world.submit(&turn, &more).await;
        assert_eq!(status, 422);
        assert_eq!(reply["context"]["reason"], "goal_more_limit");
        let mut last = answer("impossible");
        last["goals"][0]["value"] = json!(1);
        world.report(&turn, last).await;
        tick(&world).await;
        let other = deliver_goal(&mut world).await;
        assert_ne!(turn.provider, other.provider);
        world.report(&other, answer("agree")).await;
    }
    tick(&world).await;
    let request = question(&world.site.pool).await;
    tick(&world).await;
    assert_eq!(question(&world.site.pool).await, request);
    assert_eq!(
        world.site.get(path).await["project"]["goals"][0]["value"].as_f64(),
        Some(2.0)
    );
    select_as_owner(&world.site.pool, request, 1).await;
    tick(&world).await;
    assert_eq!(
        world.site.get(path).await["project"]["goals"][0]["value"].as_f64(),
        Some(1.0)
    );
    assert!(
        load(&world.site.pool, request)
            .await
            .unwrap()
            .unwrap()
            .closed_at
            .is_some()
    );
    world.site.close().await;
}

async fn goal_world(ids: &[&str]) -> World {
    let world = World::open().await;
    world.channels(json!({"codex":"4343"})).await;
    world
        .shaped("code", world::headless(), |body| {
            body["pipeline"]["stages"]
                .as_array_mut()
                .unwrap()
                .truncate(2);
            body["project"]["goals"] = ids.iter().map(|id|
            json!({"id":id,"text":id,"stage":"check","measure":"score","op":">=","value":2})
        ).collect();
        })
        .await;
    world
}

#[tokio::test]
async fn goal_review_repair_independent_choices_pg() {
    let mut world = goal_world(&["first", "second"]).await;
    let both = |choice: &str| {
        json!({"goal_review":"code","goals":[
        {"id":"first","choice":choice,"reason":"계약 한도"},
        {"id":"second","choice":choice,"reason":"비용 한도"}]})
    };
    tick(&world).await;
    tick(&world).await;
    let owner = deliver_goal(&mut world).await;
    let path = "/projects/code";
    world
        .site
        .done(
            "PATCH",
            path,
            json!({"expected_revision":1,"description":"새 설명"}),
        )
        .await;
    world.report(&owner, both("impossible")).await;
    tick(&world).await;
    let other = deliver_goal(&mut world).await;
    world.report(&other, both("agree")).await;
    tick(&world).await;
    tick(&world).await;
    let pool = world.site.pool.clone();
    let list = |kind: &'static str| events::list(&pool, "code", Some(kind), 0);
    let asked = list("goal_asked").await.unwrap();
    assert_eq!(asked.len(), 2);
    let request = |i: usize| {
        asked[i].payload["request"]
            .as_str()
            .unwrap()
            .parse::<Uuid>()
            .unwrap()
    };
    let from = crate::db::decisions::discussion::requester(&pool, request(0))
        .await
        .unwrap();
    assert_eq!(from.channel, Some(owner.channel.to_string()));
    select_as_owner(&pool, request(0), 1).await;
    tick(&world).await;
    tick(&world).await;
    assert_eq!(
        world.site.get(path).await["project"]["goals"][0]["status"],
        "사용자 답 기다림"
    );
    assert_eq!(list("goal_review").await.unwrap().len(), 2);
    select_as_owner(&pool, request(1), 1).await;
    tick(&world).await;
    assert!(world.site.get(path).await["project"].get("goals").is_none());
    assert_eq!(list("goal_asked").await.unwrap().len(), 2);
    world.site.close().await;
}

#[tokio::test]
async fn goal_review_repair_unstarted_completion_pg() {
    let mut world = goal_world(&["quality"]).await;
    world.add("code", "a", "닫힌 이슈").await;
    let done = crate::domain::pipeline::Action::Finish {
        reason: "이슈가 닫힘".into(),
    };
    let site = &world.site;
    crate::db::projects::control::act(
        &site.pool,
        &site.config.workspaces,
        ("code", "a"),
        &done,
        "tester",
    )
    .await
    .unwrap();
    tick(&world).await;
    tick(&world).await;
    let start = deliver_goal(&mut world).await;
    let answer = |choice: &str, reason: &str| json!({"goal_review":"code","goals":[{"id":"quality","choice":choice,"reason":reason}]});
    world.report(&start, answer("ok", "확인 가능")).await;
    tick(&world).await;
    tick(&world).await;
    let measured = events::list(&world.site.pool, "code", Some("goal_measured"), 0)
        .await
        .unwrap();
    assert_eq!(measured.len(), 1);
    assert!(measured[0].payload["error"].is_string());
    let owner = deliver_goal(&mut world).await;
    world
        .site
        .done(
            "POST",
            "/projects/code/stop",
            json!({"mode":"finish","reason":"점검"}),
        )
        .await;
    world
        .report(&owner, answer("impossible", "산출물 없음"))
        .await;
    tick(&world).await;
    assert!(world.quiet());
    world
        .site
        .done("POST", "/projects/code/resume", json!({"reason":"계속"}))
        .await;
    tick(&world).await;
    assert_ne!(deliver_goal(&mut world).await.provider, owner.provider);
    world.site.close().await;
}

#[tokio::test]
async fn continuing_a_goal_clears_the_previous_cancellation_pg() {
    let mut world = goal_world(&["quality"]).await;
    let more = json!({"goal_review":"code","goals":[{"id":"quality","choice":"more","reason":"새 시안을 확인해요."}]});
    tick(&world).await;
    tick(&world).await;
    let first = deliver_goal(&mut world).await;
    world.add("code", "a", "앞 시안").await;
    world.report(&first, more.clone()).await;
    world
        .site
        .done(
            "POST",
            "/projects/code/items/a/actions",
            json!({"action":"cancel","reason":"시안 변경"}),
        )
        .await;
    tick(&world).await;
    tick(&world).await;
    let path = "/projects/code";
    let before = world.site.get(path).await;
    assert!(
        before["project"]["goals"][0]["status"]
            .as_str()
            .unwrap()
            .contains("취소")
    );
    let request = question(&world.site.pool).await;
    select_as_owner(&world.site.pool, request, 2).await;
    tick(&world).await;
    tick(&world).await;
    let next = deliver_goal(&mut world).await;
    world.add("code", "b", "다음 시안").await;
    world.report(&next, more).await;
    assert_eq!(
        world.site.get(path).await["project"]["goals"][0]["status"],
        "일감 완료 기다림"
    );
    world.site.close().await;
}

#[tokio::test]
async fn a_goal_review_starts_only_when_the_leader_has_headroom_pg() {
    use super::loops::{load_is, ready_input_worker};
    let mut world = goal_world(&["first"]).await;
    ready_input_worker(&world.site.pool, world.node, "codex").await;
    load_is(&world, world.node, 5, 20.0, 600_000).await;
    for _ in 0..4 {
        tick(&world).await;
    }
    assert!(world.quiet());
    load_is(&world, world.node, 60, 100.0, 600_000).await;
    tick(&world).await;
    let turn = deliver_goal(&mut world).await;
    assert!(turn.prompt.contains("first"));
    world.site.close().await;
}

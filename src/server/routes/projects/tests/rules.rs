use super::world::{Turn, World, headless, transcript};
use super::*;
use crate::db::decisions::requests::{
    PublicationOutcome, begin_publication, load, settle_publication,
};
use crate::db::projects::{events, pipelines};
use crate::db::turns::TerminalOutcome;
use crate::db::user_sessions::{self, Secret};
use crate::server::routes::{
    decision_inbox,
    request_actor::{DashboardState, OriginRule},
};
use crate::services::discord::decisions::ask_for_run;
use uuid::Uuid;

const PIPE: &str = "/projects/code/pipeline";
const GATE: &str = "/stages/1/pass/0/value";

async fn setup(numeric: bool, approval: bool) -> World {
    let world = World::open().await;
    world.shaped("code",headless(),|body|{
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
    for stage in ["make", "check"] {
        let path = format!("/projects/code/stages/{stage}/owner");
        world
            .site
            .done("PUT", &path, json!({"owner":"coord","reason":"재생"}))
            .await;
    }
    world
}

async fn tick(world: &World) {
    let mut engine = tick_engine(world, Some(world.bots()));
    let pool = world.site.pool.clone();
    engine.post = Box::new(move |ask| {
        let pool = pool.clone();
        Box::pin(async move { ask_for_run(&pool, ask).await })
    });
    engine.tick(&world.site.config).await.unwrap();
}

async fn attempt(world: &World, id: &str, doc: &str, marks: Value) -> Value {
    let path = format!("/projects/code/items/{id}/runs");
    let mut last = Value::Null;
    for (stage, mut report) in [("make", json!({"outputs":{"doc":doc}})), ("check", marks)] {
        report["status"] = json!("ok");
        let run = world.site.done("POST", &path, json!({"stage":stage})).await;
        let result = format!(
            "/project-runs/{}/result",
            run["run"]["id"].as_str().unwrap()
        );
        last = world
            .site
            .done("POST", &result, json!({"report":report}))
            .await;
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

async fn reply(world: &World, turn: &Turn, changes: Value) {
    let id = world.finish_turn(turn, TerminalOutcome::Completed).await;
    let text = json!({"review":turn.origin,"proposals":changes}).to_string();
    transcript(&world.site.pool, turn, &id, &text, "lab-agent")
        .await
        .unwrap();
    tick(world).await;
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
        let path = format!("/project-runs/{}/result", run.as_str().unwrap());
        let mut report = marks(false);
        report["status"] = json!("ok");
        assert_eq!(
            world
                .site
                .done("POST", &path, json!({"report":report}))
                .await["accepted"],
            false
        );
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
async fn self_rule_overrules_and_questions_keep_scope_pg() {
    let world = setup(false, true).await;
    for id in ["one", "two"] {
        world.add("code", id, id).await;
        attempt(&world, id, id, marks(true)).await;
        tick(&world).await;
        tick(&world).await;
        assert!(reviews(&world).await.is_empty());
        vote(&world, id, "no").await;
    }
    let all = reviews(&world).await;
    let groups = all[0].payload["groups"].as_array().unwrap();
    for (stage, kind) in [("check", "overruled"), ("approve", "question")] {
        let group = groups
            .iter()
            .find(|g| g["stage"] == stage && g["kind"] == kind)
            .unwrap();
        assert_eq!(group["runs"].as_array().unwrap().len(), 2);
    }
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
            assert_eq!((turn.channel, turn.provider.as_str()), (4242, "claude"));
            assert!(turn.prompt.contains("설계 누락"));
            reply(&world, &turn, json!([])).await;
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

async fn mixed() -> (World, Value) {
    let mut world = setup(true, true).await;
    for (id, score, choice) in [("bad", 1, "no"), ("good", 3, "yes")] {
        world.add("code", id, id).await;
        attempt(&world, id, id, json!({"measures":{"score":score}})).await;
        vote(&world, id, choice).await;
    }
    let turn = world.rules.try_recv().unwrap();
    let before = world.site.get(PIPE).await["pipeline"].take();
    reply(
        &world,
        &turn,
        json!([{"path":GATE,"value":4,"reason":"정상 통과도 차단"},
                {"path":"/stages/2","value":null,"reason":"승인 삭제"},
                {"path":GATE,"value":2,"reason":"반려 차단"}]),
    )
    .await;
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
        &definition,
        "main",
        "수동",
    )
    .await
    .unwrap();
    reply(
        &other,
        &late,
        json!([{"path":GATE,"value":0,"reason":"늦음"}]),
    )
    .await;
    assert_eq!(other.site.get(PIPE).await["pipeline"]["revision"], 2);
    let events = events::list(&other.site.pool, "code", None, 0)
        .await
        .unwrap();
    assert!(
        json!(events)
            .to_string()
            .contains("pipeline_revision_conflict")
    );
    other.site.close().await;
}

#[tokio::test]
async fn self_rule_unsaved_proposals_ask_once_per_review_pg() {
    let (world, turn) = failed().await;
    let changes = json!([{"path":GATE,"value":0,"reason":"낮춤"},
        {"path":"/stages/1/name","value":"새 검사","reason":"명확하게"},
        {"path":"/stages/0/limit","value":4,"reason":"횟수"}]);
    reply(&world, &turn, changes).await;
    tick(&world).await;
    let pool = &world.site.pool;
    let id = question(pool).await;
    let request = load(pool, id).await.unwrap().unwrap();
    let shown = format!("{} {:?}", request.context, request.options);
    for evidence in ["검사", "새 검사", "score", "one"] {
        assert!(shown.contains(evidence), "{shown}");
    }
    assert_eq!(request.options.len(), 4);
    let answers = events::list(pool, "code", Some("rule_answer"), 0)
        .await
        .unwrap();
    let changes = answers[0].payload["proposals"].as_array().unwrap();
    let kinds: Vec<_> = changes
        .iter()
        .map(|edit| edit["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["pass", "name", "limit"]);
    select_as_owner(pool, id, 2).await;
    tick(&world).await;
    let saved = world.site.get(PIPE).await["pipeline"].take();
    assert_eq!(saved["definition"]["stages"][1]["name"], "새 검사");
    assert_eq!(saved["definition"].pointer(GATE), Some(&json!(1)));
    assert_eq!(saved["revision"], 2);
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

async fn select_as_owner(pool: &sqlx::PgPool, id: Uuid, ordinal: usize) {
    assert!(begin_publication(pool, id, 1, 1, 1, &[]).await.unwrap());
    let posted = PublicationOutcome::Disabled {
        thread_id: 2,
        message_id: 3,
    };
    assert!(settle_publication(pool, id, posted).await.unwrap());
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
    user_sessions::open_pairing(pool, 1, None, None, &browser.hash, "review")
        .await
        .unwrap();
    let pairing = user_sessions::claim_dm(pool, 1, &button.hash)
        .await
        .unwrap()
        .unwrap();
    user_sessions::press(pool, &button.hash, 1, true)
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

#[tokio::test]
async fn self_rule_long_evidence_and_brief_still_ask_pg() {
    let mut world = setup(false, false).await;
    let shared = "설계".repeat(470);
    let before = format!("{shared}기존{shared}");
    let sentence = "수정한 합격 기준마다 실패한 실행과 통과한 실행을 하나씩 대조하고, 변경한 근거를 같은 문서에 기록한다.";
    let why = "정상 통과를 막는 변경도 승인되는 일이 반복되어 실행 기록의 대조가 필요합니다.";
    let after = format!("{shared}변경 {sentence}{shared}");
    let oversized = "🔎".repeat(1600);
    let mut def = world.site.get(PIPE).await["pipeline"]["definition"].take();
    def["stages"][1]["run"]["brief"] = json!(before);
    world
        .site
        .done(
            "PUT",
            PIPE,
            json!({"expected_revision":1,"reason":"긴 지시문","definition":def}),
        )
        .await;
    world.add("code", "one", "첫째").await;
    let reason = "가".repeat(1600);
    for doc in ["a", "b"] {
        attempt(
            &world,
            "one",
            doc,
            json!({"criteria":[{"id":"done","pass":false,"reason":reason}]}),
        )
        .await;
    }
    tick(&world).await;
    let turn = world.rules.try_recv().unwrap();
    reply(
        &world,
        &turn,
        json!([{"path":"/stages/1/name","value":"새 검사","reason":"명확하게"},
        {"path":"/stages/1/run/brief","value":after,"reason":why},
        {"path":"/stages/1/name","value":"검토","reason":oversized}]),
    )
    .await;
    tick(&world).await;
    let pool = &world.site.pool;
    let request = load(pool, question(pool).await).await.unwrap().unwrap();
    let fields: [&str; 4] = [
        &request.title,
        &request.context,
        &request.agent_id,
        &request.request_ref,
    ];
    assert!(crate::domain::decision_options::fits(
        fields,
        &request.options
    ));
    assert!(request.context.contains("줄임"));
    assert_eq!(
        request
            .context
            .lines()
            .filter(|line| line.contains("가가가"))
            .count(),
        2
    );
    let detail = &request.options[1].detail;
    for shown in ["기존", "변경", "줄임", sentence, why] {
        assert!(detail.contains(shown), "{detail}");
    }
    let clipped = &request.options[2].detail;
    assert!(clipped.contains("검토"), "{clipped}");
    let hidden = oversized.chars().count() - clipped.matches('🔎').count();
    assert!(
        hidden > 0 && clipped.contains(&format!("{hidden}자 생략")),
        "{clipped}"
    );
    let answers = events::list(pool, "code", Some("rule_answer"), 0)
        .await
        .unwrap();
    assert_eq!(answers.len(), 1);
    let answer = &answers[0].payload;
    assert_eq!(answer["proposals"][1]["before"], before);
    assert_eq!(answer["proposals"][1]["value"], after);
    assert!(answer["groups"].to_string().contains(&reason));
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_auto_save_asks_remaining_on_new_revision_pg() {
    let (world, _) = mixed().await;
    let pool = &world.site.pool;
    let id = question(pool).await;
    let answers = events::list(pool, "code", Some("rule_answer"), 0)
        .await
        .unwrap();
    let answer = &answers[0].payload;
    assert_eq!(answer["revision"], 2);
    let left = answer["proposals"].as_array().unwrap();
    assert_eq!(left.len(), 2);
    assert_eq!(left[0]["kind"], "pass");
    assert_eq!(left[0]["before"], 2);
    assert_eq!(left[1]["kind"], "stage");
    select_as_owner(pool, id, 1).await;
    tick(&world).await;
    let saved = world.site.get(PIPE).await["pipeline"].take();
    assert_eq!(saved["revision"], 3);
    assert_eq!(saved["definition"].pointer(GATE), Some(&json!(4)));
    world.site.close().await;
}

#[tokio::test]
async fn self_rule_keep_releases_agent_save_pg() {
    let (world, turn) = failed().await;
    reply(
        &world,
        &turn,
        json!([{"path":GATE,"value":0,"reason":"낮춤"}]),
    )
    .await;
    let pool = &world.site.pool;
    select_as_owner(pool, question(pool).await, 2).await;
    tick(&world).await;
    let mut def = world.site.get(PIPE).await["pipeline"]["definition"].take();
    def["stages"][1]["name"] = json!("새 이름");
    let save = json!({"expected_revision":1,"reason":"사용자 요청","definition":def});
    assert!(world.site.send("PUT", PIPE, save).await.status.is_success());
    world.site.close().await;
}

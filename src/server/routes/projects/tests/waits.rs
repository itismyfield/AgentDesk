use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::world::{
    PASSED, SOON, Turn, World, answer_limit, draft, finish_turn, headless, pending, reasons, thread,
};
use super::*;
use crate::config_live_reload::install;
use crate::db::decisions::discussion::Admission;
use crate::db::projects;
use crate::db::turns::TerminalOutcome;
use crate::services::chat::pg_wakeup::FALLBACK;
use crate::services::provider_usage::snapshots::refresh_provider_pressure_from_db;
use crate::services::turn_summary_line::INTERRUPTED_MARK;
use crate::test_support::wait::{WAIT_CAP, poll_within};

const DUE: &str = "UPDATE stage_runs SET check_after = NOW() WHERE id = $1";
const OVERDUE: &str = "UPDATE stage_runs SET deadline_at = NOW() WHERE id = $1";

fn strict(body: &mut Value) {
    body["project"]["max_active_items"] = json!(1);
    let stages = &mut body["pipeline"]["stages"];
    stages[0]["limit"] = json!(1);
    stages[0]["on_limit"] = json!(["retry", "accept", "stop"]);
    stages[1]["run"]["with"] = json!({});
    stages[3]["run"]["with"] = json!({"word": "초안"});
}

fn at(value: &Value) -> DateTime<Utc> {
    value.as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn an_item_over_its_limit_asks_once_and_the_answer_is_followed_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    world.shaped("code", thread(), strict).await;
    let mut asked = Vec::new();
    for id in ["accept", "retry", "stop"] {
        world.add("code", id, "제목").await;
        let made = world.turn().await;
        world.write(&made).await;
        asked.push(world.question("code", id).await);
    }
    world
        .site
        .done(
            "POST",
            "/projects/code/items",
            json!({
                "id":"dependent", "title":"대기", "priority":"1",
                "acceptance":[{"id":"one","text":"끝"}], "depends_on":["stop"],"required_results":{"stop":"초안"}
            }),
        )
        .await;
    let context = world.request(&asked[0]).await.context;
    assert_eq!(
        context,
        "실패했습니다.\n멈췄습니다.\n다음 작업에 필요합니다.\n재시도를 권합니다."
    );
    world.pass("code", "free").await;
    let again = [&["make granted"][..], &PASSED].concat();
    let ends = [
        (
            "accept",
            "done",
            vec!["make granted", "land passed", "verify passed"],
            1,
        ),
        ("retry", "done", again, 2),
        ("stop", "failed", vec!["make stopped"], 1),
    ];
    for ((id, status, then, made), question) in ends.into_iter().zip(&asked) {
        world.decide(question, Some(id)).await;
        if id == "retry" {
            let turn = world.turn().await;
            world.write(&turn).await;
        }
        let whole = [&["make rejected", "check failed"][..], &then].concat();
        assert_eq!(world.trace("code", id, status).await, whole, "{id}");
        assert_eq!(
            item_runs(&world, "code", id)
                .await
                .iter()
                .filter(|r| r["stage_id"] == "make" && r["kind"] == "work")
                .count(),
            made
        );
    }
    let dependent = world.site.get("/projects/code/items/dependent").await["item"].take();
    assert!(
        world
            .runs(&dependent)
            .await
            .iter()
            .all(|r| r["executor"]["type"] == "decision")
    );
    let failed = world.site.get("/projects/code/items/stop").await["item"].take();
    let before = world.runs(&failed).await;
    world
        .site
        .done(
            "POST",
            "/projects/code/stop",
            json!({"mode":"finish","reason":"점검"}),
        )
        .await;
    world
        .until("/projects/code", "project", |p| p["control"] == "stopped")
        .await;
    world
        .site
        .done("POST", "/projects/code/resume", json!({"reason":"계속"}))
        .await;
    world.pass("code", "witness").await;
    world.status("code", "stop", "failed").await;
    assert_eq!(world.runs(&failed).await, before);
    assert!(
        world
            .runs(&dependent)
            .await
            .iter()
            .all(|r| r["executor"]["type"] == "decision")
    );
    assert_eq!(
        item_runs(&world, "code", "stop")
            .await
            .iter()
            .filter(|r| r["stage_id"] == "make" && r["kind"] == "work")
            .count(),
        1
    );
    for (question, effect) in asked.iter().zip(["채택", "다시", "중단"]) {
        let id = world.request(question).await.request_id;
        world.assert_result(id, effect).await;
    }
    let back = json!({"action": "reopen", "reason": "다시 본다"});
    world
        .site
        .done("POST", "/projects/code/items/stop/actions", back)
        .await;
    let again = world.question("code", "stop").await;
    assert_ne!(again["id"], asked[2]["id"]);
    world.close(server).await;
}

async fn manual_limits() -> World {
    let world = World::open().await;
    world.auto_limit.store(false, Ordering::SeqCst);
    world
}

#[tokio::test]
async fn failure_limit_before_implementation_stays_with_the_agent_pg() {
    let mut world = World::with(|s| s["projects"]["max_agent_runs"] = json!(1)).await;
    world.auto_limit.store(false, Ordering::SeqCst);
    let server = world.serve(FALLBACK);
    world.shaped("code", thread(), |body| {
        strict(body);
        let stages = &mut body["pipeline"]["stages"];
        stages[0]["name"] = json!("설계");
        stages[3] = json!({"id":"approve","name":"승인","judges":"land",
            "run":{"decision":{"ask":"구현할까요?","options":[
                {"key":"yes","label":"승인","result":"pass"},
                {"key":"again","label":"다시","result":"fail"}]}}});
        stages.as_array_mut().unwrap().push(json!({"id":"implement","name":"구현",
            "needs":["land"],"run":{"agent":"writer","brief":"구현한다"},"outputs":{"commit":"commit"}}));
    }).await;
    let draft = json!({"status":"ok","outputs":{"doc":{"text":"초안"}}});
    world.add("code", "draft", "제목").await;
    let made = world.turn().await;
    world.report(&made, draft.clone()).await;
    let first = world.turn().await;
    world.answer_limit(&first, "retry").await;
    let made = world.turn().await;
    world.report(&made, draft).await;
    let next = world.turn().await;
    let result = answer_limit(&world.site.pool, &next, "escalate", "lab-agent").await;
    assert_eq!(
        result.unwrap_err().context["reason"],
        "implementation_pending"
    );
    world.leave(&next).await;
    let requests: i64 = sqlx::query_scalar("SELECT count(*) FROM decision_requests")
        .fetch_one(&world.site.pool)
        .await
        .unwrap();
    assert_eq!(requests, 0);

    world.add("code", "ready", "초안").await;
    let made = world.turn().await;
    world.write(&made).await;
    let approval = world.turn().await;
    world.answer_limit(&approval, "escalate").await;
    assert_eq!(world.question("code", "ready").await["stage_id"], "approve");
    let item = world.status("code", "draft", "needs_decision").await;
    assert_eq!(item["pending"]["text"], "담당 에이전트의 판단을 기다려요");

    world
        .shaped("built", thread(), |body| {
            strict(body);
            world::commits(body);
        })
        .await;
    let repo = world.repository();
    world.add("built", "change", "제목").await;
    let made = world.turn().await;
    report_commit(&world, &made).await;
    let limit = world.turn().await;
    world.answer_limit(&limit, "escalate").await;
    assert_eq!(world.question("built", "change").await["kind"], "limit");
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn repeated_failure_asks_assigned_agent_before_retry_or_escalation_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world
        .shaped("code", thread(), |body| {
            strict(body);
            body["pipeline"]["stages"][0]["limit"] = json!(3);
        })
        .await;
    for id in ["retry", "escalate", "foreign", "silent"] {
        let draft =
            json!({"status":"ok","outputs":{"doc":{"text":"초안"}},"handle":{"session":id}});
        let item = json!({"id":id, "title":"제목", "body":"src/check.rs 확인", "priority":"1",
            "acceptance":[{"id":"one","text":"끝"}]});
        world.site.done("POST", "/projects/code/items", item).await;
        for _ in 0..3 {
            let made = world.turn().await;
            world.report(&made, draft.clone()).await;
        }
        let turn = world.turn().await;
        let item = world.status("code", id, "needs_decision").await;
        assert_eq!(item["pending"]["text"], "담당 에이전트의 판단을 기다려요");
        let runs = world.runs(&item).await;
        let limit = runs.iter().find(|run| run["kind"] == "limit").unwrap();
        let run_id = limit["id"].as_str().unwrap();
        assert!(turn.origin.starts_with(&format!("project-limit:{run_id}:")));
        assert_ne!(turn.channel, turn.parent);
        assert_eq!(turn.parent, 4242);
        let asked = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM decision_requests WHERE stage_run_id=$1",
            )
            .bind(Uuid::parse_str(run_id).unwrap())
        };
        assert_eq!(asked().fetch_one(&world.site.pool).await.unwrap(), 0);
        let rejected =
            |runs: &[Value]| runs.iter().filter(|by| by["outcome"] == "rejected").count();
        assert_eq!(rejected(&runs), 3);
        let failed = |turn: &Turn| {
            turn.task()["failed"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["round"].as_u64().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(failed(&turn), [1, 2, 3]);
        if id == "retry" {
            world.answer_limit(&turn, id).await;
            let path = format!("/project-runs/{run_id}");
            world
                .until(&path, "run", |by| by["outcome"] == "granted")
                .await;
            let mut feedback = None;
            for attempt in 0..3 {
                let made = world.turn().await;
                if attempt == 0 {
                    feedback = Some(world.work(&made).await);
                }
                world.report(&made, draft.clone()).await;
            }
            world.status("code", id, "needs_decision").await;
            let next = world.turn().await;
            world.pass("code", "witness").await;
            assert_eq!(failed(&next), [4, 5, 6]);
            assert!(
                answer_limit(&world.site.pool, &next, "retry", "lab-agent")
                    .await
                    .is_err()
            );
            world.answer_limit(&next, "escalate").await;
            let question = world.question("code", id).await;
            assert_ne!(question["id"], limit["id"]);
            assert_eq!(rejected(&world.runs(&item).await), 6);
            let feedback = feedback.unwrap();
            let feedback = reasons(&feedback);
            assert!(feedback.contains(&"제목이 빠졌습니다"));
            assert!(feedback.iter().any(|reason| reason.contains("src/a.rs")));
            assert_eq!(asked().fetch_one(&world.site.pool).await.unwrap(), 0);
            world.decide(&question, Some("stop")).await;
            world.status("code", id, "failed").await;
        } else if id == "escalate" {
            world.answer_limit(&turn, id).await;
            let question = world.question("code", id).await;
            assert_eq!(question["id"], limit["id"]);
            let context = world.request(&question).await.context;
            assert_eq!(
                context,
                "실패했습니다.\n멈췄습니다.\n다음 작업에 필요합니다.\n재시도를 권합니다."
            );
            assert_eq!(asked().fetch_one(&world.site.pool).await.unwrap(), 1);
        } else {
            if id == "foreign" {
                assert!(
                    answer_limit(&world.site.pool, &turn, "retry", "fixture-other-agent")
                        .await
                        .is_err()
                );
            }
            let witness = format!("free-{id}");
            world.pass("code", &witness).await;
            world.status("code", id, "needs_decision").await;
            assert_eq!(asked().fetch_one(&world.site.pool).await.unwrap(), 0);
            assert_eq!(rejected(&world.runs(&item).await), 3);
            assert!(world.quiet());
        }
    }
    world.close(server).await;
}

#[tokio::test]
async fn a_sent_pre_thread_limit_is_resumed_on_upgrade_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world.shaped("code", thread(), strict).await;
    world.add("code", "fix", "제목").await;
    let made = world.turn().await;
    world.write(&made).await;
    let old = world.turn().await;
    let run = world
        .until(&old.run(), "run", |r| {
            r["evidence"]["limit_review"]["sent"] == true
        })
        .await;
    drop(server);
    world.sql("UPDATE stage_runs SET evidence=evidence #- '{limit_review,thread}' #- '{limit_review,token}' WHERE id=$1", &run).await;
    let engine = tick_engine(&world, Some(world.bots()));
    engine.tick(&world.site.config).await.unwrap();
    engine.tick(&world.site.config).await.unwrap();
    let next = world.turn().await;
    assert_eq!(next.run(), old.run());
    assert_ne!(next.channel, next.parent);
    assert!(world.quiet());
    world.answer_limit(&next, "escalate").await;
    assert_eq!(world.question("code", "fix").await["id"], run["id"]);
    world.site.close().await;
}

#[tokio::test]
async fn an_unanswered_first_review_before_implementation_is_asked_again_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world.shaped("code", headless(), |body| {
        strict(body);
        let stages = &mut body["pipeline"]["stages"];
        stages.as_array_mut().unwrap().push(json!({"id":"implement","name":"구현",
            "needs":["land"],"run":{"agent":"writer","brief":"구현한다"},"outputs":{"commit":"commit"}}));
    }).await;
    world.add("code", "fix", "제목").await;
    let turn = world.turn().await;
    world.leave(&turn).await;
    world.waits("code", "fix", "retry_after").await;
    assert_eq!(
        world.site.get(&turn.run()).await["run"]["outcome"],
        "errored"
    );
    world.close(server).await;
}

#[tokio::test]
async fn an_owner_turn_that_ended_without_a_choice_is_asked_again_pg() {
    let mut world = ops_world("claude").await;
    world.auto_limit.store(false, Ordering::SeqCst);
    let server = world.serve(SOON);
    world.shaped("code", headless(), strict).await;
    world.add("code", "fix", "제목").await;
    for (outcome, minutes) in [
        (TerminalOutcome::Failed, 0),
        (TerminalOutcome::Cancelled, 0),
        (TerminalOutcome::Completed, 3),
    ] {
        let turn = world.turn().await;
        let ended_at = Utc::now() - TimeDelta::minutes(minutes);
        finish_turn(&world.site.pool, &turn, outcome, "lab-agent", ended_at)
            .await
            .unwrap();
        let item = world.waits("code", "fix", "retry_after").await;
        let ended = world.runs(&item).await.pop().unwrap();
        assert_eq!(ended["outcome"], "errored");
        world
            .sql(
                "UPDATE stage_runs SET settled_at = settled_at - INTERVAL '1 hour' WHERE id = $1",
                &ended,
            )
            .await;
    }
    let retry = world.turn().await;
    let now = Utc::now() + TimeDelta::minutes(6);
    let alert = poll_within(
        async || {
            check_waits(&world, now).await;
            world.try_turn()
        },
        WAIT_CAP,
        "an owner wait alert",
    )
    .await
    .unwrap();
    assert!(
        alert.prompt.contains("제출하지 않고 끝났습니다"),
        "{}",
        alert.prompt
    );
    check_waits(&world, now).await;
    assert!(world.quiet(), "the same wait is notified once");
    world.leave(&alert).await;
    world.answer_limit(&retry, "retry").await;
    world.status("code", "fix", "done").await;
    world.close(server).await;
}

#[tokio::test]
async fn an_owner_must_complete_the_decision_and_repeated_submissions_post_once_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world.shaped("code", thread(), strict).await;
    world.add("code", "fix", "제목").await;
    let made = world.turn().await;
    world.write(&made).await;
    let turn = world.turn().await;
    let run = world.site.get(&turn.run()).await["run"].take();
    let options = run["input"]["ask"]["options"].as_array().unwrap();
    assert_eq!(run["attempt"], 2);
    let task = turn.task();
    assert_eq!(
        task["failed"],
        json!([{"round":1,"reasons":["제목이 빠졌습니다"]}])
    );
    assert!(task.get("attempt").is_none());
    assert!(!turn.prompt.contains("run show"));
    let mut spec = turn.decision();
    let submit = async |spec: &Value| {
        let file = world.file("decision.json", &json!({"decision":spec}).to_string());
        world
            .cli(&turn.told("run submit").replace("<JSON 파일>", &file))
            .await
    };
    spec["recommend"] = Value::Null;
    let (status, reply) = submit(&spec).await;
    assert_eq!(status, 422);
    assert!(reply.to_string().contains("recommend"));
    spec["recommend"] = json!("가".repeat(1401));
    assert_eq!(submit(&spec).await.0, 422);
    spec = turn.decision();
    spec["options"][0]["key"] = json!("foreign");
    assert_eq!(submit(&spec).await.0, 422);
    let count = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM decision_requests WHERE stage_run_id IS NOT NULL",
        )
        .fetch_one(&world.site.pool)
    };
    assert_eq!(count().await.unwrap(), 0);
    let spec = turn.decision();
    for _ in 0..3 {
        let (status, reply) = submit(&spec).await;
        assert_eq!(status, 200, "{reply}");
        assert!(reply["request_id"].is_string());
    }
    assert_eq!(count().await.unwrap(), 1);
    let request = world.request(&run).await;
    assert_eq!(request.options[0].detail, "결과 1");
    for (stored, original) in request.options.iter().zip(options) {
        assert_eq!(json!(stored.key), original["key"]);
    }
    world.decide(&run, Some("retry")).await;
    let made = world.turn().await;
    world.write(&made).await;
    world.status("code", "fix", "done").await;
    world.close(server).await;
}

#[tokio::test]
async fn an_owner_question_refused_once_is_sent_again_for_the_same_run_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world.shaped("code", headless(), strict).await;
    world.busy.store(true, Ordering::SeqCst);
    world.add("code", "fix", "제목").await;
    let turn = world.turn().await;
    assert!(!world.busy.load(Ordering::SeqCst));
    world.answer_limit(&turn, "retry").await;
    let item = world.status("code", "fix", "done").await;
    let runs = world.runs(&item).await;
    assert!(runs.iter().all(|run| run["outcome"] != "errored"));
    assert!(world.quiet());
    world.close(server).await;
}

#[tokio::test]
async fn an_open_limit_follows_the_current_owner_and_channel_pg() {
    let mut world = World::with(|s| s["projects"]["paused_providers"] = json!(["codex"])).await;
    world.auto_limit.store(false, Ordering::SeqCst);
    let server = world.serve(SOON);
    world.shaped("code", thread(), strict).await;
    world.add("code", "fix", "제목").await;
    let made = world.turn().await;
    world.write(&made).await;
    let first = world.turn().await;
    assert_eq!(first.parent, 4242);
    let patch = json!({"expected_revision":1, "decision_agent":"loose"});
    world.site.done("PATCH", "/projects/code", patch).await;
    assert_eq!(world.turn().await.parent, 4343);
    sqlx::query("UPDATE agents SET provider = 'codex' WHERE id = 'loose'")
        .execute(&world.site.pool)
        .await
        .unwrap();
    world.pass("code", "free").await;
    assert!(world.quiet());
    let mut config = (*world.site.config).clone();
    config.projects.paused_providers.clear();
    install(config);
    let switched = world.turn().await;
    assert_eq!(
        (switched.parent, switched.provider.as_str()),
        (4343, "codex")
    );
    assert!(
        answer_limit(&world.site.pool, &first, "escalate", "lab-agent")
            .await
            .is_err()
    );
    let patch = json!({"expected_revision":2, "decision_agent":"lab-agent"});
    world.site.done("PATCH", "/projects/code", patch).await;
    let back = world.turn().await;
    assert_eq!(back.parent, 4242);
    world.channels(json!({"claude":"4444"})).await;
    let moved = world.turn().await;
    assert_eq!(moved.parent, 4444);
    assert!(
        answer_limit(&world.site.pool, &back, "retry", "lab-agent")
            .await
            .is_err()
    );
    world.answer_limit(&moved, "escalate").await;
    let question = world.question("code", "fix").await;
    let request = world.request(&question).await;
    assert_eq!(request.target_channel_id, "4444");
    world.close(server).await;
}

#[tokio::test]
async fn project_limit_waits_for_its_own_turn_pg() {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::queue::input_owner::{
        admission::{Admission as OwnerAdmission, admit_with_context},
        drive::grant_stalled_for_tests,
        start::original,
    };
    use crate::services::chat::runtime_store::allocate_and_publish_process_generation_for_tests;
    use crate::services::provider::CancelToken;
    use crate::services::routines::discord_port::RoutineTurnStartRequest;
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, QueuePersistenceContext};

    let mut world = manual_limits().await;
    let _generation = allocate_and_publish_process_generation_for_tests(true);
    let server = world.serve(SOON);
    world.shaped("code", headless(), strict).await;
    world.add("code", "fix", "제목").await;
    let turn = world.turn().await;
    let channel = ChannelId::new(turn.channel);
    let provider = ProviderKind::from_str(&turn.provider).unwrap();
    let queue = QueuePersistenceContext::new(&provider, "input-owner", None);
    let registry = ChannelMailboxRegistry::default();
    let mailbox = registry.handle(channel);
    mailbox.v2_ensure_channel(&queue, channel).await.unwrap();
    let running = Arc::new(CancelToken::new());
    assert!(
        mailbox
            .try_start_turn(running, UserId::new(7), MessageId::new(1))
            .await
    );
    let mut context = json!({"origin":"headless", "source":RoutineTurnStartRequest::SOURCE,
        "metadata":turn.metadata});
    let (input, ticket) = original(&mailbox, ("", turn.channel, &turn.prompt), &mut context)
        .await
        .unwrap();
    let admitted = admit_with_context(&mailbox, &input, ticket, context).await;
    assert!(
        matches!(admitted, OwnerAdmission::Accepted(_)),
        "{admitted:?}"
    );
    let next = || grant_stalled_for_tests(mailbox.clone(), turn.channel);
    assert!(
        next().await.is_none(),
        "limit question joined the running turn"
    );
    mailbox.finish_turn(queue).await;
    let (_, delivered) = next().await.expect("limit question after the running turn");
    assert_eq!(delivered.message_id, input.message_id);
    assert_eq!(delivered.text, turn.prompt);
    world.close(server).await;
}

#[tokio::test]
async fn a_limit_answer_loses_authority_when_the_channel_moves_before_approval_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world.shaped("code", thread(), strict).await;
    world.add("code", "fix", "제목").await;
    let made = world.turn().await;
    world.write(&made).await;
    let turn = world.turn().await;
    world.channels(json!({"claude":"4444"})).await;
    assert!(
        answer_limit(&world.site.pool, &turn, "retry", "lab-agent")
            .await
            .is_err()
    );
    let current = world.turn().await;
    assert_eq!(current.parent, 4444);
    world.answer_limit(&current, "escalate").await;
    let question = world.question("code", "fix").await;
    assert_eq!(world.request(&question).await.target_channel_id, "4444");
    assert_eq!(
        item_runs(&world, "code", "fix")
            .await
            .iter()
            .filter(|r| r["stage_id"] == "make" && r["kind"] == "work")
            .count(),
        1
    );
    world.close(server).await;
}

#[tokio::test]
async fn run_show_names_the_round_of_every_result_taken_below_the_bar_pg() {
    let world = World::open().await;
    let server = world.serve(FALLBACK);
    let approved = |body: &mut Value| {
        let stages = &mut body["pipeline"]["stages"];
        stages[0]["limit"] = json!(1);
        stages[0]["on_limit"] = json!("best");
        stages[1]["run"]["with"] = json!({});
        stages[3] = json!({"id": "approve", "name": "승인", "judges": "land", "needs": ["make"],
            "run": {"decision": {"ask": "확정할까요?", "options": [
                {"key": "approve", "label": "확정", "result": "pass"},
                {"key": "rework", "label": "다시", "result": "fail"}]}}});
    };
    world.shaped("code", headless(), approved).await;
    world.add("code", "fix", "제목").await;
    let question = world.question("code", "fix").await;

    let id = question["id"].as_str().unwrap();
    let (_, shown) = world.cli(&format!("agentdesk project run show {id}")).await;
    assert_eq!(
        shown["work"]["why"],
        json!(["구현 1회차: 제목이 빠졌습니다"])
    );
    world.close(server).await;
}

fn pictures() -> [Vec<u8>; 2] {
    const SMALL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR42mMwBAAAMwAyxxqb7AAAAABJRU5ErkJggg==";
    const WHOLE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    [SMALL, WHOLE].map(|by| STANDARD.decode(by).unwrap())
}

async fn put_picture(world: &World, bytes: &[u8]) -> String {
    let path = world.tools.path().join("result");
    std::fs::write(&path, bytes).unwrap();
    let put = "agentdesk project artifact put --agent lab-agent --media image/png";
    let (_, stored) = world.cli(&format!("{put} {}", path.display())).await;
    stored["artifact"]["hash"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_person_sees_a_picture_of_each_draft_to_pick_or_accept_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    let [preview, picture] = pictures();
    let (small, whole) = (
        put_picture(&world, &preview).await,
        put_picture(&world, &picture).await,
    );
    let (drawn, words) = (
        put_picture(&world, b"drawn").await,
        put_picture(&world, b"words").await,
    );
    let nowhere = format!("sha256:{}", "0".repeat(64));
    let seen = json!({"outputs": {"doc": drawn}, "preview": small});
    let text = json!({"outputs": {"doc": words}});
    let lost = json!({"outputs": {"doc": words}, "preview": nowhere});
    let art = json!([seen, {"outputs": {"doc": whole}}, lost]);
    let by_a_person = |body: &mut Value| {
        body["pipeline"]["stages"] = json!([
            {"id": "make", "name": "구현", "run": {"agent":"writer","brief":"만든다"},
             "outputs": {"doc": "file"}, "candidates": 3, "limit": 1,
             "on_limit": ["retry", "accept", "stop"]},
            {"id": "check", "name": "고르기", "judges": "make", "run": {"decision": {
                "ask": "어느 것을 쓸까요?",
                "options": [{"key": "again", "label": "다시", "result": "fail"}]}}}]);
    };
    world.shaped("code", thread(), by_a_person).await;
    for (id, drafts) in [("art", art), ("text", json!([text, seen]))] {
        world.add("code", id, "제목").await;
        let made = world.turn().await;
        world
            .report(&made, json!({"status": "ok", "candidates": drafts}))
            .await;
    }

    let place = |choice: &str, hash: &str| format!("option:{choice}-{}", &hash[7..15]);
    let shown = async |question: &Value| {
        let request = world.request(question).await;
        let places = request.images.into_iter().map(|by| by.place.unwrap());
        places.zip(request.uploads).collect::<BTreeMap<_, _>>()
    };
    let first = (place("pick", &drawn), preview);
    let question = world.question("code", "text").await;
    assert_eq!(shown(&question).await, BTreeMap::from([first.clone()]));
    let question = world.question("code", "art").await;
    let each = [first, (place("pick", &whole), picture.clone())];
    assert_eq!(shown(&question).await, BTreeMap::from(each));
    world.decide(&question, Some("again")).await;

    let limit = |runs: &Value| {
        let mut runs = runs.as_array().unwrap().iter();
        runs.any(|run| run["kind"] == "limit")
    };
    world.until("/project-runs", "runs", limit).await;
    let question = world.question("code", "art").await;
    let best = [(place("accept-1", &whole), picture)];
    assert_eq!(shown(&question).await, BTreeMap::from(best));
    world.decide(&question, Some("accept")).await;
    let steps = ["make rejected", "check failed", "make granted"];
    assert_eq!(world.steps("code", "art").await, steps);

    world
        .shaped("gallery", thread(), |body| {
            by_a_person(body);
            body["pipeline"]["stages"][1]["run"]["decision"]["images"] = json!(["doc"]);
        })
        .await;
    let drafts: Vec<_> = [&small, &whole, &words]
        .into_iter()
        .map(|doc| json!({"outputs":{"doc":doc},"preview":small}))
        .collect();
    world.add("gallery", "votes", "고르기").await;
    let made = world.turn().await;
    world
        .report(&made, json!({"status":"ok","candidates":drafts}))
        .await;
    let request = world
        .request(&world.question("gallery", "votes").await)
        .await;
    assert_eq!(request.uploads.len(), 4);
    let places: Vec<_> = request.images.iter().map(|i| i.place.as_deref()).collect();
    assert_eq!(places.len(), 4);
    assert!(
        places[..3]
            .iter()
            .all(|p| p.is_some_and(|p| p.starts_with("option:pick-")))
    );
    assert_eq!(
        (places[3], request.images[3].caption.as_deref()),
        (None, Some("doc"))
    );
    assert!(request.context.contains("doc(네 장을 넘음)"));
    world.close(server).await;
}

#[tokio::test]
async fn a_question_shows_the_chosen_pictures_and_names_the_missing_ones_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    let shape = |body: &mut Value, select: bool| {
        body["pipeline"]["stages"] = json!([
            {"id":"make","name":"그리기","run":headless(),"outputs":{"before":"file","after":"file"}},
            {"id":"check","name":"확인","judges":"make","run":{"decision":{
                "ask":"이대로 갈까요?","options":[
                {"key":"yes","label":"좋다","result":"pass"},
                {"key":"again","label":"다시","result":"fail"}]}}}]);
        if select {
            body["pipeline"]["stages"][1]["run"]["decision"]["images"] = json!(["before", "after"]);
        }
    };
    world
        .shaped("code", headless(), |body| shape(body, true))
        .await;
    world
        .shaped("plain", headless(), |body| shape(body, false))
        .await;
    let [before, after] = pictures();
    let first = put_picture(&world, &before).await;
    let second = put_picture(&world, &after).await;
    let report = |first: &str, second: &str| json!({"status":"ok","outputs":{"after":second,"before":first}});
    let both = report(&first, &second);
    let original = super::world::decision(2)["context"]
        .as_str()
        .unwrap()
        .to_owned();

    for (project, item, selected) in [("code", "shown", true), ("plain", "unselected", false)] {
        world.answers(&format!("write-{item}"), &both);
        world.add(project, item, "사진").await;
        let run = world.question(project, item).await;
        let request = world.request(&run).await;
        assert_eq!(request.context, original);
        if selected {
            let labels: Vec<_> = request
                .images
                .iter()
                .map(|i| (i.caption.as_deref(), i.place.as_deref()))
                .collect();
            assert_eq!(labels, [(Some("before"), None), (Some("after"), None)]);
            assert_eq!(request.uploads, [before.clone(), after.clone()]);
        } else {
            assert!(request.images.is_empty() && request.uploads.is_empty());
        }
        world.decide(&run, Some("yes")).await;
    }

    let nowhere = format!("sha256:{}", "0".repeat(64));
    let large = put_picture(&world, &vec![0; (2 << 20) + 1]).await;
    world.answers("write-gaps", &report(&nowhere, &large));
    world.auto_limit.store(false, Ordering::SeqCst);
    world.add("code", "gaps", "빠진 사진").await;
    let turn = world.turn().await;
    let id: Uuid = turn.origin.split(':').nth(1).unwrap().parse().unwrap();
    let mut spec = turn.decision();
    let units = |v: &Value| v.as_str().unwrap().encode_utf16().count();
    let options: usize = spec["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| units(&o["label"]) + units(&o["effect"]))
        .sum();
    let used = 36 + "lab-agent".len() + units(&spec["title"]) + units(&spec["context"]) + options;
    let padding = "가".repeat(1400 - used);
    for field in ["context", "recommend"] {
        spec[field] = json!(format!("{}{padding}", spec[field].as_str().unwrap()));
    }
    let report = json!({"decision":spec});
    let token = turn.told("run submit").split_whitespace().nth(8);
    let owner = crate::domain::pipeline::digest(&turn.origin);
    let submit = crate::services::chat::decisions::project::submit(
        &world.site.pool,
        &world.site.config,
        id,
        "lab-agent",
        token,
        &report,
        &owner,
    );
    crate::services::chat::local_api::with_scoped_for_tests(world.port, None, submit)
        .await
        .unwrap();
    let run = world.question("code", "gaps").await;
    let request = world.request(&run).await;
    assert!(request.images.is_empty() && request.uploads.is_empty());
    assert_eq!(
        request.context,
        format!("{original}{padding}\n빠진 사진: before(파일 없음), after(너무 큼)")
    );
    assert_eq!(
        request
            .options
            .iter()
            .filter_map(|o| o.key.as_deref())
            .collect::<Vec<_>>(),
        ["yes", "again"]
    );
    world.decide(&run, Some("yes")).await;
    world.close(server).await;
}

#[tokio::test]
async fn a_judge_of_drafts_reads_and_answers_by_draft_even_when_one_is_left_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    world.flag("check-fix.hold");
    let drafts = |body: &mut Value| {
        let stages = body["pipeline"]["stages"].as_array_mut().unwrap();
        stages.truncate(2);
        stages[0]["candidates"] = json!(3);
        stages[0]["outputs"] = json!({"doc": "file"});
        stages.push(json!({
            "id": "pick", "name": "고르기", "judges": "make", "needs": ["check"],
            "run": {"decision": {
                "ask": "어느 것을 쓸까요?",
                "options": [{"key": "again", "label": "다시", "result": "fail"}]}}}));
    };
    world.shaped("code", thread(), drafts).await;
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    let doc = format!("sha256:{}", "ab".repeat(32));
    let draft = json!({"outputs": {"doc": doc}});
    let other = format!("sha256:abababab{}", "cd".repeat(28));
    let ambiguous = json!({"status": "ok", "candidates": [draft, {"outputs": {"doc": other}}]});
    let (status, refused) = world.submit(&turn, &ambiguous).await;
    assert_eq!(status, 422);
    assert_eq!(refused["context"]["reason"], "candidates_mismatch");
    let made = world.work(&turn).await["submit"].take();
    let doc = made["candidates"][0]["outputs"]["doc"].clone();
    world.report(&turn, made).await;

    let given = world.called("check-fix", 1).await[0]["runs"][0].take();
    let (name, draft) = given["inputs"]["make"]
        .as_object()
        .unwrap()
        .iter()
        .next()
        .unwrap();
    assert_eq!(draft["doc"]["hash"], doc);
    let path = format!("/project-runs/{}", given["run_id"].as_str().unwrap());
    let form = world.site.get(&path).await["work"]["submit"].take();
    let asked: Vec<_> = form["candidates"].as_object().unwrap().keys().collect();
    assert_eq!(asked, [name]);
    world.answers("check-fix", &form);
    world.lift("check-fix.hold");
    let question = world.question("code", "fix").await;
    world.decide(&question, Some("pick")).await;
    let steps = world.steps("code", "fix").await;
    assert_eq!(steps, ["make passed", "check passed", "pick passed"]);
    world.close(server).await;
}

#[tokio::test]
async fn a_person_decides_a_judging_stage_pg() {
    let world = World::open().await;
    let server = world.serve(FALLBACK);
    let by_a_person = |body: &mut Value| {
        body["pipeline"]["stages"][1] = json!({
            "id": "check", "name": "고르기", "judges": "make", "run": {"decision": {
                "ask": "이대로 갈까요?", "options": [
                    {"key": "yes", "label": "좋다", "result": "pass"},
                    {"key": "again", "label": "다시", "result": "fail"}]}}});
    };
    world.shaped("code", headless(), by_a_person).await;
    world.add("code", "fix", "초안").await;
    let question = world.question("code", "fix").await;
    world.decide(&question, Some("yes")).await;
    assert_eq!(world.steps("code", "fix").await, PASSED);
    world.close(server).await;
}

#[tokio::test]
async fn an_expired_bound_decision_stops_its_run_once_even_after_restart_pg() {
    let mut world = World::open().await;
    world.project("code", headless()).await;
    let engine = || tick_engine(&world, Some(world.bots()));
    let posts = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM decision_requests WHERE stage_run_id IS NOT NULL",
        )
        .fetch_one(&world.site.pool)
    };
    let cases = ["expired", "chosen", "pending", "closed"];
    for id in cases {
        world.add("code", id, "초안").await;
        let ask = json!({"stage":"make", "question":"고르세요", "options":[
            {"key":"go", "label":"진행", "recommendation_percent":50},
            {"key":"stop", "label":"중단","ends_item":true, "recommendation_percent":50}]});
        world
            .site
            .done("POST", &format!("/projects/code/items/{id}/ask"), ask)
            .await;
    }
    engine().tick(&world.site.config).await.unwrap();
    let mut questions = Vec::new();
    for id in cases {
        let question = world.question("code", id).await;
        let request = world.request(&question).await;
        assert!(request.expires_at.is_none());
        assert!(request.closed_at.is_none());
        assert!(request.record_only);
        let percentages: Vec<_> = request
            .options
            .iter()
            .map(|o| o.recommendation_percent)
            .collect();
        assert_eq!(percentages, [Some(50), Some(50)]);
        questions.push(question);
    }
    assert_eq!(posts().await.unwrap() as usize, cases.len());
    world.decide(&questions[1], Some("stop")).await;
    world.dismiss(&questions[3]).await;
    let expire = "UPDATE decision_requests SET expires_at = NOW() - INTERVAL '1 hour'
                  WHERE stage_run_id = $1 AND expires_at IS NULL";
    for question in &questions[..2] {
        world.sql(expire, question).await;
    }

    let mut first = None;
    for _ in 0..2 {
        engine().tick(&world.site.config).await.unwrap();
        let mut settled = Vec::new();
        for (id, question) in cases.into_iter().zip(&questions) {
            let runs = item_runs(&world, "code", id).await;
            assert_eq!(runs.len(), 1, "{id}: {runs:?}");
            let run = &runs[0];
            assert_eq!(run["id"], question["id"]);
            let request = world.request(question).await;
            if id == "pending" {
                assert!(run["outcome"].is_null());
                assert!(request.closed_at.is_none());
                assert!(request.expires_at.is_none());
            } else {
                assert_eq!(run["outcome"], "stopped", "{id}: {run}");
                assert!(!run["settled_at"].is_null(), "{id}");
                match id {
                    "expired" => {
                        assert_eq!(run["evidence"]["error"], "결정 기한이 지났어요.");
                        assert_eq!(request.conclusion.as_deref(), Some("기한 만료"));
                        assert!(request.closed_at.is_some());
                    }
                    "chosen" => {
                        assert_eq!(run["verdict"]["choice"], "stop");
                        assert!(run["evidence"]["error"].is_null());
                        assert_eq!(request.selected_option, Some(2));
                    }
                    "closed" => {
                        assert_eq!(run["evidence"]["error"], "고르지 않고 닫았어요.");
                    }
                    _ => unreachable!(),
                }
            }
            let run_id: uuid::Uuid = run["id"].as_str().unwrap().parse().unwrap();
            let transitions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM project_events WHERE run_id = $1
                 AND kind = 'run_changed' AND payload->>'state' = 'settled'",
            )
            .bind(run_id)
            .fetch_one(&world.site.pool)
            .await
            .unwrap();
            assert_eq!(transitions, i64::from(id != "pending"), "{id}");
            assert!(world.calls(&format!("write-{id}")).is_empty(), "{id}");
            settled.push((run["settled_at"].clone(), request.closed_at));
        }
        if let Some(first) = &first {
            assert_eq!(&settled, first);
        } else {
            first = Some(settled);
        }
        assert_eq!(posts().await.unwrap() as usize, cases.len());
        let requests: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_requests")
            .fetch_one(&world.site.pool)
            .await
            .unwrap();
        assert_eq!(requests, cases.len() as i64);
        let deliveries: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM decision_delivery_attempts")
            .fetch_one(&world.site.pool)
            .await
            .unwrap();
        assert_eq!(deliveries, 0);
    }
    for id in ["chosen", "expired", "closed"] {
        let path = format!("/projects/code/items/{id}");
        let item = world.site.get(&path).await["item"].take();
        let why = match id {
            "chosen" => "중단",
            "expired" => "결정 기한이 지났어요.",
            _ => "고르지 않고 닫았어요.",
        };
        assert_eq!(item["status_reason"]["stopped"], why, "{id}");
        if id == "chosen" {
            assert!(item["waiting"].is_null());
            assert_eq!(item["phases"][0]["kind"], "user_stopped");
        } else {
            assert_eq!(item["waiting"]["reason"], "failed");
        }
    }
    assert!(world.quiet());
    world.site.close().await;
}

#[tokio::test]
async fn a_question_that_cannot_be_posted_is_tried_again_less_and_less_often_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    world
        .shaped("code", json!({"agent":"loose","provider":"claude"}), strict)
        .await;
    let pool = world.site.pool.clone();
    let channel = async |id: Option<&str>| {
        let change = "UPDATE agents SET discord_channel_id = $1 WHERE id = 'lab-agent'";
        let changed = sqlx::query(change).bind(id).execute(&pool);
        changed.await.unwrap();
    };
    channel(None).await;
    world.add("code", "fix", "제목").await;
    let made = world.turn().await;
    world.write(&made).await;
    for minutes in [1, 5, 15, 60] {
        if minutes > 1 {
            let question = world.question("code", "fix").await;
            world.decide(&question, None).await;
        }
        let item = world.waits("code", "fix", "retry_after").await;
        let until = at(&item["status_reason"]["waiting"][0]["until"]);
        let ended = world.runs(&item).await.pop().unwrap();
        assert_eq!(ended["outcome"], "errored");
        let paused = until - at(&ended["settled_at"]);
        assert_eq!(paused, TimeDelta::minutes(minutes));
        let waits = item["status_reason"]["waiting"].as_array().unwrap();
        assert_eq!(
            waits.iter().any(|w| w["reason"] == "unposted"),
            minutes >= 15
        );
        let later =
            "UPDATE stage_runs SET settled_at = settled_at - INTERVAL '1 hour' WHERE id = $1";
        channel(Some("4242")).await;
        world.sql(later, &ended).await;
    }
    let question = world.question("code", "fix").await;
    world.dismiss(&question).await;
    world.status("code", "fix", "failed").await;
    world.close(server).await;
}

#[tokio::test]
async fn a_stopped_project_starts_nothing_until_it_resumes_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    world.project("other", thread()).await;
    for (mode, ended) in [("immediate", "land cancelled"), ("finish", "land passed")] {
        let [works, asks, late] = ["works", "asks", "late"].map(|id| format!("{mode}-{id}"));
        let hold = format!("land-{works}.hold");
        world.flag(&hold);
        world.shaped(mode, thread(), strict).await;
        world.add(mode, &asks, "제목").await;
        let made = world.turn().await;
        world.write(&made).await;
        let question = world.question(mode, &asks).await;
        world.add(mode, &works, "초안").await;
        let made = world.turn().await;
        world.write(&made).await;
        world.called(&format!("land-{works}"), 1).await;
        let path = format!("/projects/{mode}");
        let stop = json!({"mode": mode, "reason": "점검"});
        let stopping = world.site.done("POST", &format!("{path}/stop"), stop).await;
        assert_eq!(stopping["project"]["control"], "stopping");
        if mode == "finish" {
            world.lift(&hold);
        }
        let stopped = |project: &Value| project["control"] == "stopped";
        world.until(&path, "project", stopped).await;
        world.add(mode, &late, "초안").await;
        world.pass("other", &format!("{mode}-probe")).await;
        let steps = world.trace(mode, &works, "running").await;
        assert_eq!(steps, ["make passed", "check passed", ended]);
        assert!(
            item_runs(&world, mode, &late)
                .await
                .iter()
                .all(|run| run["started_at"].is_null())
        );

        if mode == "immediate" {
            world.lift(&hold);
        }
        let path = format!("{path}/resume");
        let resumed = world
            .site
            .done("POST", &path, json!({"reason": "끝"}))
            .await;
        assert_eq!(resumed["project"]["control"], "running");
        world.status(mode, &works, "done").await;
        let made = world.turn().await;
        assert!(made.prompt.contains(&late));
        world.write(&made).await;
        assert_eq!(world.steps(mode, &late).await, PASSED);
        let again = world.question(mode, &asks).await;
        assert_ne!(again["id"], question["id"]);
        let late = world.choose(&question, "accept").await;
        assert_eq!(late, Admission::Closed);
    }
    world.close(server).await;
}

#[tokio::test]
async fn independent_items_progress_but_only_a_landed_predecessor_releases_one_turn_pg() {
    let mut world = World::with(|s| s["projects"]["max_agent_runs"] = json!(2)).await;
    world
        .shaped("graph", thread(), |body| {
            body["pipeline"]["release_after"] = json!("land");
            let stages = body["pipeline"]["stages"].as_array_mut().unwrap();
            stages[2]["outputs"]["main_commit"] = json!("commit");
            let mut ci = stages[1].clone();
            ci["id"] = json!("ci");
            ci["name"] = json!("CI");
            stages.insert(2, ci);
            body["project"]["max_active_items"] = json!(2);
        })
        .await;
    for id in ["a", "c"] {
        world
            .site
            .done(
                "POST",
                "/projects/graph/items",
                json!({
                    "id":id, "title":"초안", "priority":"1", "repo":"owner/repo", "issue_number":17,
                    "closes_issue":false, "acceptance":[{"id":"one","text":"끝"}]
                }),
            )
            .await;
    }
    world
        .site
        .done(
            "POST",
            "/projects/graph/items",
            json!({
                "id":"b", "title":"초안", "priority":"1","acceptance":[{"id":"one","text":"끝"}],
                "depends_on":["a"],"required_results":{"a":"착지 커밋"}
            }),
        )
        .await;
    let a_path = "/projects/graph/items/a";
    let revision = world.site.get(a_path).await["item"]["revision"].take();
    for (dependency, why) in [
        ("b", "dependency_cycle"),
        ("missing", "dependency_not_found"),
    ] {
        let patch = json!({"expected_revision":revision,"depends_on":[dependency],"required_results":{(dependency):"커밋"}});
        world
            .site
            .send("PATCH", a_path, patch)
            .await
            .refused(422, why);
    }
    let sha = "a".repeat(40);
    for id in ["a", "b", "c", "witness"] {
        world.answers(
            &format!("land-{id}"),
            &json!({"status":"ok","outputs":{"main":{"text":"초안"},"main_commit":sha}}),
        );
    }
    world.flag("land-a.hold");
    let server = world.serve(SOON);
    let (one, two) = (world.turn().await, world.turn().await);
    let first = world.write(&one).await;
    let second = world.write(&two).await;
    let mut starting = [
        first["item"]["id"].as_str().unwrap(),
        second["item"]["id"].as_str().unwrap(),
    ];
    assert_eq!(first["item"]["issue"], 17);
    assert_eq!(second["item"]["issue"], 17);
    assert_ne!(first["item"]["branch"], second["item"]["branch"]);
    assert_ne!(first["run_id"], second["run_id"]);
    starting.sort_unstable();
    assert_eq!(starting, ["a", "c"]);
    world.status("graph", "c", "done").await;
    world.called("land-a", 1).await;
    let waiting = world.site.get("/projects/graph/items/b").await["item"].take();
    let a = world.site.get("/projects/graph/items/a").await["item"].take();
    let proof = world.runs(&a).await;
    for judge in ["check", "ci"] {
        assert!(
            proof
                .iter()
                .any(|r| r["stage_id"] == judge && r["outcome"] == "passed")
        );
    }
    assert!(
        world
            .runs(&waiting)
            .await
            .iter()
            .all(|r| r["executor"]["type"] == "decision")
    );
    assert!(world.quiet());
    world.lift("land-a.hold");
    let b = world.turn().await;
    let written = world.write(&b).await;
    assert_eq!(written["item"]["id"], "b");
    world.status("graph", "b", "done").await;
    let proof = world.runs(&a).await;
    let landed = proof.iter().find(|r| r["stage_id"] == "land").unwrap();
    assert_eq!(landed["outputs"][0]["outputs"]["main_commit"]["hash"], sha);
    world.status("graph", "a", "done").await;
    drop(server);
    let server = world.serve(SOON);
    world.add("graph", "witness", "초안").await;
    let probe = world.turn().await;
    assert_eq!(world.write(&probe).await["item"]["id"], "witness");
    world.status("graph", "witness", "done").await;
    let runs = world.runs(&waiting).await;
    let make = runs.iter().filter(|r| r["stage_id"] == "make");
    let (questions, work): (Vec<_>, Vec<_>) =
        make.partition(|r| r["kind"] == "ask" && r["executor"]["type"] == "decision");
    assert!(questions.len() <= 1);
    assert!(questions.iter().all(|r| r["outcome"] == "superseded"));
    assert_eq!(work.len(), 1);
    assert_eq!(work[0]["kind"], "work");
    assert_eq!(work[0]["executor"]["type"], "agent");
    assert_eq!(work[0]["id"], written["run_id"]);
    assert!(world.quiet());
    world.close(server).await;
}

async fn idle_session(world: &World, turn: &Turn) {
    sqlx::query(
        "INSERT INTO sessions (session_key,agent_id,status,thread_channel_id)
        VALUES ($1,'lab-agent','idle',$2)",
    )
    .bind(format!("idle-{}", turn.channel))
    .bind(turn.channel.to_string())
    .execute(&world.site.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn pipeline_save_keeps_running_work_on_its_revision_and_starts_new_work_on_the_next_pg() {
    let mut world = World::open().await;
    world.project("code", thread()).await;
    world.add("code", "work", "초안").await;
    let server = world.serve(SOON);
    let turn = world.turn().await;
    world
        .until(&turn.run(), "run", |r| r["state"] == "started")
        .await;
    let path = "/projects/code/pipeline";
    let old = world.site.get(path).await["pipeline"].take();
    let mut definition = old["definition"].clone();
    definition["stages"][0]["name"] = json!("새 단계");
    let save = |expected: i64, dry_run: bool| json!({"definition":definition,"expected_revision":expected,"reason":"구조 변경","dry_run":dry_run});
    let tried = world.site.done("PUT", path, save(1, true)).await;
    assert_eq!(tried["old_definition_items"], 1);
    assert_eq!(world.site.get(path).await["pipeline"]["id"], old["id"]);
    world.site.done("PUT", path, save(1, false)).await;
    let new = world.site.get(path).await["pipeline"].take();
    assert_eq!(new["revision"], 2);

    let item = "/projects/code/items/work";
    world
        .site
        .send(
            "POST",
            &format!("{item}/repin"),
            json!({"reason":"새 단계"}),
        )
        .await
        .refused(409, "project_session_live");
    let revision = world.site.get(item).await["item"]["revision"].take();
    let rewire = json!({"expected_revision":revision,"depends_on":[]});
    world
        .site
        .send("PATCH", item, rewire)
        .await
        .refused(409, "project_session_live");
    world.write(&turn).await;
    let finished = world.status("code", "work", "done").await;
    world.add("code", "next", "초안").await;
    let turn = world.turn().await;
    world.write(&turn).await;
    let started_later = world.status("code", "next", "done").await;
    for (item, pinned) in [(&finished, &old), (&started_later, &new)] {
        let runs = world.runs(item).await;
        assert!(runs.len() > 1);
        assert!(
            runs.iter()
                .all(|r| r["pipeline_revision_id"] == pinned["id"])
        );
    }

    idle_session(&world, &turn).await;
    let controls = &world.site.get("/projects/code").await["project"]["controls"];
    assert_eq!(controls["sessions"], 1);
    assert!(controls["graph_denied"].is_null());
    world.site.done("PUT", path, save(2, false)).await;

    world.add("code", "last", "초안").await;
    let turn = world.turn().await;
    world
        .until(&turn.run(), "run", |r| r["state"] == "started")
        .await;
    let stop = json!({"mode":"finish","reason":"점검"});
    world.site.done("POST", "/projects/code/stop", stop).await;
    world
        .site
        .send("PUT", path, save(3, false))
        .await
        .refused(409, "project_stopping");
    world.write(&turn).await;
    world
        .until("/projects/code", "project", |p| p["control"] == "stopped")
        .await;
    idle_session(&world, &turn).await;
    world
        .site
        .send("PUT", path, save(3, false))
        .await
        .refused(409, "project_session_live");
    world.close(server).await;
}

#[tokio::test]
async fn stopping_reconciles_an_already_issued_external_handle_without_starting_a_successor_pg() {
    for mode in ["finish", "immediate"] {
        let world = World::open().await;
        let mut remote = pending(json!({"deployment":73}));
        remote["check_after_s"] = json!(3600);
        world.answers("land-fix", &remote);
        world.project("deploy", headless()).await;
        world.add("deploy", "fix", "초안").await;
        let server = world.serve(SOON);
        let runs = world
            .until("/project-runs", "runs", |rs| {
                rs.as_array()
                    .unwrap()
                    .iter()
                    .any(|r| r["handle"]["deployment"] == 73 && !r["check_after"].is_null())
            })
            .await;
        let run = runs
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["handle"]["deployment"] == 73)
            .unwrap();
        drop(server);
        let stop = json!({"mode":mode,"reason":"대사"});
        let accepted = world.site.done("POST", "/projects/deploy/stop", stop).await;
        assert_eq!(accepted["project"]["control"], "stopping");
        sqlx::query("UPDATE project_events SET created_at=now()-interval '11 minutes' WHERE project_id='deploy' AND kind='project_stopping'")
            .execute(&world.site.pool).await.unwrap();
        let item = world.site.get("/projects/deploy/items/fix").await["item"].take();
        assert_eq!(item["pending"]["text"], "착지 단계가 끝나기를 기다려요");
        let project = world.site.get("/projects/deploy").await["project"].take();
        assert_eq!(
            project["controls"]["waiting_reason"],
            item["pending"]["text"]
        );
        world.lift("land-fix.answer");
        world.sql(DUE, run).await;
        let server = world.serve(SOON);
        world
            .until("/projects/deploy", "project", |p| p["control"] == "stopped")
            .await;
        let last = world
            .site
            .get(&format!("/project-runs/{}", run["id"].as_str().unwrap()))
            .await;
        assert_eq!(last["run"]["outcome"], "passed");
        assert_eq!(world.trace("deploy", "fix", "running").await, PASSED[..3]);
        let calls = world.called("land-fix", 2).await;
        let again = &calls[1]["runs"][0];
        assert_eq!(again["run_id"], run["id"]);
        assert_eq!(again["handle"], remote["handle"]);
        assert_eq!(again["resume"], true);
        world.close(server).await;
    }
}

#[tokio::test]
async fn a_stop_committed_before_tool_start_never_starts_the_claimed_command_pg() {
    use crate::db::projects::runs;

    for mode in ["finish", "immediate"] {
        for claimed in [false, true] {
            let world = World::open().await;
            world
                .shaped("release", headless(), |body| {
                    body["pipeline"]["stages"] = json!([{
                        "id":"deploy","name":"배포","run":{"tool":"land"},"outputs":{"main":"data"}
                    }]);
                })
                .await;
            let observed = world.site.get("/projects/release").await["project"].take();
            let latest = || {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COALESCE(MAX(seq),0) FROM project_events WHERE project_id='release'",
                )
                .fetch_one(&world.site.pool)
            };
            let seen = latest().await.unwrap();
            world.add("release", "target", "초안").await;
            let item = world.site.get("/projects/release/items/target").await["item"].take();
            let uid = item["uid"].as_str().unwrap().parse().unwrap();
            let config = &world.site.config;
            let seat = runs::Seat {
                seat: true,
                load: &|_, _, _| Ok(0),
                ..runs::NO_SEAT
            };
            let (_, reserved) =
                runs::plan(&world.site.pool, &config.workspaces, uid, seat, "server")
                    .await
                    .unwrap();
            assert_eq!(reserved.len(), 1);
            let id = reserved[0].id;
            if claimed {
                let used = runs::consume(
                    &world.site.pool,
                    &config.workspaces,
                    &config.projects.resources,
                    id,
                    world.node,
                )
                .await
                .unwrap();
                assert_eq!(used.len(), 1);
                let fake = json!({"report":{"status":"ok","outputs":{"main":"PASS"}}});
                world
                    .site
                    .send("POST", &format!("/project-runs/{id}/result"), fake)
                    .await
                    .refused(409, "token_mismatch");
            }
            assert!(world.calls("land-target").is_empty());
            assert!(latest().await.unwrap() > seen);
            let current = world.site.get("/projects/release").await["project"].take();
            assert_eq!(current["control_epoch"], observed["control_epoch"]);
            assert_eq!(current["pipeline_revision"], observed["pipeline_revision"]);
            let prior_epoch = current["control_epoch"].as_i64().unwrap();
            let stop = json!({"mode":mode,"reason":"스냅샷을 읽은 뒤 새 사건"});
            let accepted = world
                .site
                .done("POST", "/projects/release/stop", stop)
                .await;
            assert_ne!(accepted["project"]["control"], observed["control"]);
            assert_eq!(accepted["project"]["control_epoch"], prior_epoch + 1);
            let server = world.serve(SOON);
            world
                .until("/projects/release", "project", |p| {
                    p["control"] == "stopped"
                })
                .await;
            let history = world.runs(&item).await;
            assert_eq!(history.len(), 1);
            assert_eq!(history[0]["id"], id.to_string());
            assert!(!history[0]["outcome"].is_null());
            assert!(history[0]["evidence"]["tool_intent"].is_null());
            assert!(world.calls("land-target").is_empty(), "{mode} / {claimed}");
            world.close(server).await;
        }
    }
}

#[tokio::test]
async fn a_tool_lost_in_a_restart_lets_the_project_stop_and_asks_before_it_runs_again_pg() {
    let world = World::open().await;
    let mut server = world.serve(SOON);
    for (mode, lost) in [
        ("finish", true),
        ("immediate", true),
        ("finish", false),
        ("immediate", false),
    ] {
        let id = &format!("{mode}-{lost}");
        let (path, land) = (format!("/projects/{id}"), format!("land-{id}"));
        let (hold, broken) = (format!("{land}.hold"), format!("{land}.broken"));
        world.flag(&hold);
        world.project(id, headless()).await;
        world.add(id, id, "초안").await;
        world.called(&land, 1).await;
        drop(server);
        let stop = json!({"mode": mode, "reason": "점검"});
        world.site.done("POST", &format!("{path}/stop"), stop).await;
        if lost {
            world.flag(&broken);
        }
        world.lift(&hold);
        server = world.serve(SOON);
        let stopped = |project: &Value| project["control"] == "stopped";
        world.until(&path, "project", stopped).await;
        world.called(&land, 1).await;

        let resume = json!({"reason": "끝"});
        world
            .site
            .done("POST", &format!("{path}/resume"), resume)
            .await;
        if lost {
            let question = world.question(id, id).await;
            world.called(&land, 1).await;
            let item = world.site.get(&format!("{path}/items/{id}")).await;
            let mut runs = world.runs(&item["item"]).await;
            runs.retain(|run| run["stage_id"] == "land");
            let log = format!("{}.log", runs[0]["id"].as_str().unwrap());
            let log = std::fs::read_to_string(world.runner().dir.join(log)).unwrap();
            assert!(!log.contains("다시 부릅니다"), "{id}: {log}");
            world.lift(&broken);
            world.decide(&question, Some("retry")).await;
            world.status(id, id, "done").await;
            world.called(&land, 2).await;
        } else {
            assert_eq!(world.steps(id, id).await, PASSED);
            world.called(&land, 1).await;
        }
    }
    world.close(server).await;
}

#[tokio::test]
async fn an_immediate_stop_ends_a_turn_and_closes_its_session_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    world.project("thread", thread()).await;
    world.add("thread", "thread", "초안").await;
    let turn = world.turn().await;
    let started = |run: &Value| run["state"] == "started";
    world.until(&turn.run(), "run", started).await;
    let session = "INSERT INTO sessions (session_key, agent_id, status, thread_channel_id)
                   VALUES ('lab:thread', 'lab-agent', 'idle', $1)";
    let session = sqlx::query(session).bind(turn.channel.to_string());
    session.execute(&world.site.pool).await.unwrap();
    let path = "/projects/thread";
    let stop = json!({"mode": "immediate", "reason": "점검"});
    world.site.done("POST", &format!("{path}/stop"), stop).await;
    let stopped = |project: &Value| project["control"] == "stopped";
    world.until(path, "project", stopped).await;
    let steps = world.trace("thread", "thread", "running").await;
    assert_eq!(steps, ["make cancelled"]);
    let open = "SELECT COUNT(*) FROM sessions WHERE status <> 'disconnected'";
    let open: i64 = sqlx::query_scalar(open)
        .fetch_one(&world.site.pool)
        .await
        .unwrap();
    assert_eq!(open, 0);
    world.close(server).await;
}

#[tokio::test]
async fn an_overdue_project_rechecks_once_when_the_thread_is_idle_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    world.add("code", "old", "초안").await;
    let first = world.turn().await;
    let run = world
        .until(&first.run(), "run", |r| r["state"] == "started")
        .await;
    drop(server);
    let report = json!({"status":"pending","reason":"빌드 중","check_after_s":1});
    world.report(&first, report).await;
    let engine = tick_engine(&world, Some(world.bots()));
    let path = "/projects/code/items/old";
    let age =
        "UPDATE stage_runs SET check_after = check_after - INTERVAL '151 seconds' WHERE id=$1";
    world.sql(age, &run).await;
    engine.tick(&world.site.config).await.unwrap();
    let before = world.site.get(path).await["item"]["pending"].clone();
    world.sql(age, &run).await;
    tick_engine(&world, None)
        .tick(&world.site.config)
        .await
        .unwrap();
    let card = world.site.get(path).await;
    let text = card["item"]["pending"]["text"].as_str().unwrap();
    assert_ne!(Some(text), before["text"].as_str());
    assert!(text.contains("봇") && text.contains("KST"), "{text}");
    assert!(world.quiet());
    world.busy.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        engine.tick(&world.site.config).await.unwrap();
    }
    let card = world.site.get(path).await;
    assert!(
        card["item"]["pending"]["text"]
            .as_str()
            .unwrap()
            .contains("다시 부르지 못했어요"),
        "{card}"
    );
    world
        .report(
            &first,
            json!({"status":"pending","reason":"빌드 중","check_after_s":600}),
        )
        .await;
    engine.tick(&world.site.config).await.unwrap();
    assert!(world.quiet());
    let card = world.site.get(path).await;
    assert!(
        !card["item"]["pending"]["text"]
            .as_str()
            .unwrap()
            .contains("멈췄어요"),
        "{card}"
    );
    world.sql(DUE, &run).await;
    for _ in 0..4 {
        engine.tick(&world.site.config).await.unwrap();
    }
    let next = world.turn().await;
    assert_eq!(next.origin, format!("{}:1", first.origin));
    assert_eq!(next.channel, first.channel);
    assert!(world.quiet());
    world.site.close().await;
}

#[tokio::test]
async fn an_overdue_project_checks_its_worker_before_recalling_pg() {
    use crate::services::cluster::node_registry::register_boot_for_tests;
    use crate::services::session_forwarding::loopback_seam::allow_loopback_for_test;
    use axum::response::{IntoResponse, Response};
    let mut world = World::with(|s| s["workspaces"]["lab"]["nodes"] = json!(["here"])).await;
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    world.add("code", "old", "초안").await;
    let first = world.turn().await;
    let run = world
        .until(&first.run(), "run", |r| r["state"] == "started")
        .await;
    drop(server);
    assert_eq!(run["node_id"], "here");
    world.report(&first, pending(Value::Null)).await;
    world
        .sql(
            "UPDATE stage_runs SET check_after = NOW() - INTERVAL '6 minutes' WHERE id=$1",
            &run,
        )
        .await;
    let pool = world.site.pool.clone();
    crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_keyed(
        &pool,
        "handoff",
        first.channel,
        None,
    )
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _permit = allow_loopback_for_test(addr);
    let mut config = (*world.site.config).clone();
    let cluster = &mut config.cluster;
    cluster.enabled = true;
    cluster.instance_id = Some("here".into());
    cluster.api_base_url = Some(format!("http://{addr}"));
    cluster.nodes.insert(
        "here".into(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: cluster.api_base_url.clone(),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
        },
    );
    register_boot_for_tests(&pool, &config, crate::config::ClusterRole::Runner)
        .await
        .unwrap();
    install(config.clone());
    let mut state = world.site.state.clone();
    state.health_registry = Some(Arc::new(
        crate::services::chat::outbound::registry::new_registry(),
    ));
    let api = domains::runtime::project_runs(state.clone()).with_state(state);
    let queued = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let waiting = queued.clone();
    let handoff = axum::middleware::map_response(move |response: Response| {
        let (pool, queued) = (pool.clone(), waiting.clone());
        async move {
            if response.status().is_success() {
                if queued.load(Ordering::SeqCst) {
                    return axum::Json(true).into_response();
                }
                sqlx::query("UPDATE sessions SET status='turn_active' WHERE session_key='handoff' AND status='idle'")
                    .execute(&pool).await.unwrap();
            }
            response
        }
    });
    let app = Router::new().nest("/api", api).layer(handoff);
    let remote = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let mut leader = tick_engine(&world, Some(world.bots()));
    leader.node = "leader".into();
    for reason in ["이전 입력", "세션"] {
        leader.tick(&config).await.unwrap();
        let card = world.site.get("/projects/code/items/old").await;
        assert!(
            card["item"]["pending"]["text"]
                .as_str()
                .unwrap()
                .contains(reason),
            "{card}"
        );
        queued.store(false, Ordering::SeqCst);
        leader.bots = None;
    }
    sqlx::query("UPDATE sessions SET status='aborted' WHERE session_key='handoff'")
        .execute(&world.site.pool)
        .await
        .unwrap();
    leader.tick(&config).await.unwrap();
    let worker = world.serve_node(SOON, false);
    assert_eq!(world.turn().await.origin, format!("{}:1", first.origin));
    leader.tick(&config).await.unwrap();
    assert!(world.quiet());
    remote.abort();
    world.close(worker).await;
}

#[tokio::test]
async fn a_turn_that_ends_without_a_report_is_asked_once_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    world.project("code", thread()).await;
    for id in ["answers", "silent"] {
        world.add("code", id, "초안").await;
        let turn = world.turn().await;
        world.leave(&turn).await;
        let asked = world.turn().await;
        assert_eq!(asked.channel, turn.channel);
        assert_eq!(asked.origin, format!("{}:1", turn.origin));
        assert!(asked.prompt.starts_with("결과를 받지 못했습니다"));
        if id == "answers" {
            world.write(&asked).await;
            assert_eq!(world.steps("code", id).await, PASSED);
        } else {
            world.leave(&asked).await;
            world.waits("code", id, "retry_after").await;
            assert_eq!(world.trace("code", id, "running").await, ["make errored"]);
        }
    }
    assert!(world.quiet());
    world.close(server).await;
}

#[tokio::test]
async fn verifier_without_a_test_situation_asks_then_checks_the_same_work_pg() {
    let mut world = World::open().await;
    world.channels(json!({"codex":"4343"})).await;
    world.shaped("code", thread(), |body| {
        body["pipeline"]["roles"] = json!({
            "verifier":[thread()],
            "verify":[codex_thread()]
        });
        body["pipeline"]["stages"] = json!([
            {"id":"make","name":"완료 기록","run":{"agent":"verifier","brief":"초안"},"outputs":{"doc":"data"}},
            {"id":"verify","name":"확인","judges":"make","run":{"agent":"verify","brief":"확인"},"criteria":"acceptance"}
        ]);
        world::commits(body);
    }).await;
    let server = world.serve(SOON);
    let repo = world.repository();
    world.add("code", "fix", "초안").await;
    let make = world.turn().await;
    assert!(!make.prompt.contains("verification.setup"));
    assert!(world.work(&make).await.get("verification").is_none());
    report_commit(&world, &make).await;
    let verify = world.turn().await;
    assert!(verify.prompt.contains("verification.setup"));
    let mut task = world.work(&verify).await;
    let mut blocked = task["verification"]["blocked"].take();
    assert_eq!(blocked["status"], "needs_decision");
    let reason = "연결할 시험 기기가 없습니다. 준비한 뒤 다시 확인할까요?";
    blocked["question"] = json!(reason);
    world.report(&verify, blocked).await;
    let question = world.question("code", "fix").await;
    assert_eq!(question["input"]["ask"]["question"], reason);
    world.decide(&question, Some("retry")).await;
    let again = world.turn().await;
    let next = world.work(&again).await;
    assert_eq!(next["stage"]["id"], "verify");
    let commit = &task["inputs"]["make"]["commit"];
    assert!(!commit.is_null());
    assert_eq!(&next["inputs"]["make"]["commit"], commit);
    let evidence = json!({"id":"done","pass":true,"reason":"시험 기기로 초안을 열어 확인"});
    world
        .report(&again, json!({"status":"ok","criteria":[evidence]}))
        .await;
    assert_eq!(
        world.steps("code", "fix").await,
        [
            "make passed",
            "verify needs_decision",
            "verify granted",
            "verify passed"
        ]
    );
    drop(repo);
    world.close(server).await;
}

async fn assert_item_card(world: &World, tone: &str, headline: &str, why: &str) {
    use crate::domain::ids::ChannelId;
    use crate::domain::outbound::outbox::CardNotice;
    use crate::services::chat::delegation_card::send_notice;
    use crate::services::chat::test_fixtures::discord_http::MockDiscord;

    let lines = item_lines(world).await;
    let cards: Vec<Value> = sqlx::query_scalar(
        "SELECT session_notice FROM message_outbox WHERE reason_code = 'project_item'
         AND session_notice->>'kind' <> 'person'",
    )
    .fetch_all(&world.site.pool)
    .await
    .unwrap();
    assert_eq!(cards.len(), 1, "{lines:?}");
    let card: CardNotice = serde_json::from_value(cards.into_iter().next().unwrap()).unwrap();
    let (actual, title) = card.headline();
    assert_eq!(actual, tone, "{card:?}");
    assert!(title.contains(headline), "{card:?}");
    let reason = card.reason.as_deref().unwrap_or_default();
    assert!(
        reason.contains(why) && reason.lines().count() == 1,
        "{card:?}"
    );
    assert!(lines.contains(&card.plain()), "{lines:?}");

    let discord = MockDiscord::channel(4242).await;
    send_notice(
        &discord.http,
        ChannelId::new(4242),
        &card,
        12,
        "project-test",
    )
    .await
    .unwrap();
    let sent = discord.successful_requests_for(4242);
    let payload: Value = serde_json::from_str(sent[0].splitn(3, ' ').nth(2).unwrap()).unwrap();
    let panel = &payload["components"][0];
    let text = panel["components"][0]["content"].as_str().unwrap();
    assert!(
        text.contains(headline) && text.lines().any(|line| line.contains(why)),
        "{text}"
    );
    if tone == "실패" {
        assert!(
            text.lines().any(|line| !line.contains(why)
                && line.contains("선택")
                && line.contains("주세요")),
            "사용자가 무엇을 선택해야 하는지 빠졌어요. {text}"
        );
    }
    assert_eq!(
        panel["accent_color"],
        if tone == "실패" {
            0xE74C3C
        } else {
            16_705_372
        }
    );
}

#[tokio::test]
async fn only_the_marked_choice_ends_the_item_without_restarting_design_pg() {
    for (choice, outcome) in [("drop", "stopped"), ("stop", "granted")] {
        let mut world = World::open().await;
        let server = world.serve(SOON);
        world
            .shaped("code", thread(), |body| {
                body["pipeline"]["stages"][0]["name"] = json!("설계");
            })
            .await;
        world.add("code", "fix", "초안").await;
        let first = world.turn().await;
        let ask = json!({"status":"needs_decision","question":"설계를 계속할까요?","options":[
            {"key":"drop","label":"이미 해결된 문제예요","ends_item":true},
            {"key":"stop","label":"설계 계속하기","ends_item":false}
        ]});
        world.report(&first, ask).await;
        let question = world.question("code", "fix").await;
        world.decide(&question, Some(choice)).await;
        let path = format!("/project-runs/{}", question["id"].as_str().unwrap());
        let settled = world
            .until(&path, "run", |run| run["state"] == "settled")
            .await;
        assert_eq!(settled["outcome"], outcome);
        if choice == "drop" {
            drop(server);
            assert_item_card(&world, "멈춤", "하지 않기로 했어요", "이미 해결된 문제예요").await;
            let item = world.site.get("/projects/code/items/fix").await;
            assert_eq!(world.runs(&item["item"]).await.len(), 2);
            assert!(world.quiet());
            world.site.close().await;
        } else {
            let again = world.turn().await;
            world.write(&again).await;
            world.status("code", "fix", "done").await;
            world.close(server).await;
        }
    }
}

#[tokio::test]
async fn cancelling_an_item_shows_the_persons_reason_without_a_failure_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    world.add("code", "fix", "초안").await;
    let first = world.turn().await;
    world
        .report(&first, json!({"status":"pending","check_after_s":600}))
        .await;
    world.leave(&first).await;
    let why = "다른 작업에서 해결했어요";
    let action = json!({"action":"cancel","reason":why});
    world
        .site
        .done("POST", "/projects/code/items/fix/actions", action)
        .await;
    world.status("code", "fix", "cancelled").await;
    drop(server);
    assert_item_card(&world, "멈춤", "하지 않기로 했어요", why).await;
    world.site.close().await;
}

#[tokio::test]
async fn a_failure_needing_a_person_shows_the_reason_and_next_action_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    world.shaped("code", thread(), strict).await;
    world.add("code", "fix", "초안").await;
    let first = world.turn().await;
    let why = "필수 입력 파일이 없어요";
    world
        .report(&first, json!({"status":"failed","reason":why}))
        .await;
    world.question("code", "fix").await;
    drop(server);
    assert_item_card(&world, "실패", "실패", why).await;
    world.site.close().await;
}

#[tokio::test]
async fn a_turn_may_ask_a_person_and_look_again_later_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    world.add("code", "fix", "초안").await;
    let first = world.turn().await;
    let ask = json!({"status": "needs_decision", "question": "어느 쪽으로 갈까요?", "options": [
        {"key": "a", "label": "첫째"}, {"key": "b", "label": "둘째"}]});
    world.report(&first, ask).await;
    let question = world.question("code", "fix").await;
    world.decide(&question, Some("b")).await;

    let turn = world.turn().await;
    let started = |run: &Value| run["state"] == "started";
    world.until(&turn.run(), "run", started).await;
    world.stalled.send_replace(true);
    world.add("code", "early", "초안").await;
    world.turn().await;
    let later = json!({"status": "pending", "check_after_s": 1, "reason": "아직 이릅니다"});
    world.report(&turn, later).await;
    world.leave(&turn).await;
    world.stalled.send_replace(false);
    let again = world.turn().await;
    assert_eq!((again.run(), again.channel), (turn.run(), first.channel));
    let head = again.prompt.lines().next().unwrap();
    assert!(head.starts_with("다시 확인할 시각입니다"), "{head}");
    assert_eq!(reasons(&world.write(&again).await), ["둘째"]);
    let steps = world.steps("code", "fix").await;
    let whole = [&["make needs_decision", "make granted"][..], &PASSED].concat();
    assert_eq!(steps, whole);
    assert!(world.quiet());
    world.close(server).await;
}

#[tokio::test]
async fn project_limit_survives_a_failed_refresh_until_reset_pg() {
    use crate::services::analytics::api_usage::store_external_usage_pg;
    use crate::services::provider_usage::snapshots::project_reset;

    let world = World::open().await;
    let pool = &world.site.pool;
    let store = |at, reset: i64| {
        let data = json!({"buckets":[{"name":"5h","utilization":100,"reset":reset}]});
        store_external_usage_pg(pool, "claude", "default", Some(data), Some(at), at)
    };
    let wait = |now| project_reset("claude", false, false, Some(95), now);
    assert!(store(1_000_000, 2_000).await.unwrap());
    refresh_provider_pressure_from_db(pool).await;
    assert_eq!(wait(1_000), Some(2_000));
    let offline =
        sqlx::postgres::PgPoolOptions::new().connect_lazy_with((*pool.connect_options()).clone());
    offline.close().await;
    refresh_provider_pressure_from_db(&offline).await;
    assert_eq!(wait(1_999), Some(2_000));
    assert_eq!(wait(2_000), None);
    assert!(store(2_000_000, 3_000).await.unwrap());
    refresh_provider_pressure_from_db(pool).await;
    assert_eq!(wait(2_000), Some(3_000));
    world.site.close().await;
}

#[tokio::test]
async fn turns_beyond_the_limit_wait_their_turn_pg() {
    let one = |source: &mut Value| {
        source["projects"]["max_agent_runs"] = json!(1);
        source["projects"]["paused_providers"] = json!(["codex"]);
    };
    let mut world = World::with(one).await;
    let server = world.serve(SOON);
    world.channels(json!({"codex": "4343"})).await;
    let paused = json!({"agent": "lab-agent", "provider": "codex"});
    let either = |body: &mut Value| body["pipeline"]["roles"]["writer"] = json!([paused, thread()]);
    world.shaped("code", thread(), either).await;
    world.add("code", "first", "초안").await;
    let turn = world.turn().await;
    assert_eq!(turn.provider, "claude");
    world.add("code", "second", "초안").await;
    let second = world.waits("code", "second", "agent_runs_full").await;
    assert_eq!(second["pending"]["text"], "시작할 자리가 나기를 기다려요");
    assert!(world.quiet());
    let started = |run: &Value| run["state"] == "started";
    let first = world.until(&turn.run(), "run", started).await;
    let later = json!({"status": "pending", "check_after_s": 3600, "reason": "아직 이릅니다"});
    world.report(&turn, later).await;
    world.leave(&turn).await;
    let rests = |item: &Value| item["pending"]["reason"] == "result";
    world
        .until("/projects/code/items/first", "item", rests)
        .await;
    let next = world.turn().await;
    assert!(next.prompt.contains("second"), "{}", next.prompt);
    world.sql(DUE, &first).await;
    world.project("hidden", headless()).await;
    world.add("hidden", "probe", "초안").await;
    assert_eq!(world.steps("hidden", "probe").await, PASSED);
    assert!(world.quiet());
    world.write(&next).await;
    let again = world.turn().await;
    assert_eq!(again.run(), turn.run());
    world.write(&again).await;
    for id in ["first", "second"] {
        assert_eq!(world.steps("code", id).await, PASSED);
    }

    let pool = world.site.pool.clone();
    let used = "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
                VALUES ('claude', 'default', '{\"buckets\": [{\"name\": \"5h\", \"utilization\": 100}]}',
                        EXTRACT(EPOCH FROM NOW())::BIGINT)";
    sqlx::query(used).execute(&pool).await.unwrap();
    refresh_provider_pressure_from_db(&pool).await;
    world.add("code", "third", "초안").await;
    let third = world.waits("code", "third", "provider_limited").await;
    assert_eq!(third["pending"]["text"], "AI 사용 한도가 풀리기를 기다려요");
    assert!(world.quiet());
    let reset = sqlx::query("DELETE FROM rate_limit_cache");
    reset.execute(&pool).await.unwrap();
    refresh_provider_pressure_from_db(&pool).await;
    let turn = world.turn().await;
    world.auto_limit.store(false, Ordering::SeqCst);
    world.shaped("limit", headless(), strict).await;
    world.add("limit", "fix", "제목").await;
    world.status("limit", "fix", "needs_decision").await;
    world.add("hidden", "busy", "초안").await;
    world.status("hidden", "busy", "done").await;
    assert!(world.quiet());
    sqlx::query(used).execute(&pool).await.unwrap();
    refresh_provider_pressure_from_db(&pool).await;
    world.write(&turn).await;
    assert_eq!(world.steps("code", "third").await, PASSED);
    let waiting = world.quiet();
    sqlx::query("DELETE FROM rate_limit_cache")
        .execute(&pool)
        .await
        .unwrap();
    refresh_provider_pressure_from_db(&pool).await;
    assert!(waiting);
    let owner = world.turn().await;
    world.add("code", "fourth", "초안").await;
    world.waits("code", "fourth", "agent_runs_full").await;
    assert!(world.quiet());
    world.answer_limit(&owner, "retry").await;
    world.status("limit", "fix", "done").await;
    let next = world.turn().await;
    world.write(&next).await;
    assert_eq!(world.steps("code", "fourth").await, PASSED);
    world.close(server).await;
}

#[tokio::test]
async fn a_free_seat_goes_to_urgent_work_then_to_the_quieter_project_and_to_begun_items_pg() {
    let one = |source: &mut Value| source["projects"]["max_agent_runs"] = json!(1);
    let mut world = World::with(one).await;
    let server = world.serve(FALLBACK);
    for project in ["app", "code", "tools"] {
        world.project(project, thread()).await;
    }
    world.rank("tools", "asker", "초안", "2").await;
    let turn = world.turn().await;
    let ask = json!({"status": "needs_decision", "question": "어느 쪽으로 갈까요?", "options": [
        {"key": "a", "label": "첫째"}, {"key": "b", "label": "둘째"}]});
    world.report(&turn, ask).await;
    let question = world.question("tools", "asker").await;
    world.rank("tools", "holder", "초안", "1").await;
    let mut before = None;
    for (project, id) in [
        ("tools", "holder"),
        ("code", "soon"),
        ("tools", "asker"),
        ("code", "later"),
        ("app", "hotfix"),
        ("code", "urgent"),
        ("tools", "newer"),
    ] {
        let turn = world.turn().await;
        assert!(turn.prompt.contains(id), "{id}: {}", turn.prompt);
        if id == "urgent" {
            world.lift("check-later.hold");
            world.status("code", "later", "done").await;
        }
        if let Some((project, id)) = before.replace((project, id)) {
            if id == "later" {
                world.reached("check-later", 1).await;
            } else {
                world.status(project, id, "done").await;
            }
        }
        if id == "holder" {
            world.rank("code", "later", "초안", "1").await;
            world.rank("code", "soon", "초안", "0'").await;
            world.rank("tools", "newer", "초안", "1").await;
            world.decide(&question, Some("a")).await;
            world.waits("tools", "asker", "agent_runs_full").await;
        }
        if id == "later" {
            world.flag("check-later.hold");
            world.rank("app", "hotfix", "초안", "0").await;
            world.rank("code", "urgent", "초안", "0").await;
        }
        assert!(world.quiet());
        world.write(&turn).await;
    }
    world.status("tools", "newer", "done").await;
    world.close(server).await;
}

#[tokio::test]
async fn a_tool_that_must_wait_lets_the_next_item_use_its_seat_pg() {
    let one = |source: &mut Value| {
        source["projects"]["resources"]["land"] = json!(1);
        source["workspaces"]["lab"]["tools"]["land"]["resource"] = json!("land");
    };
    let world = World::with(one).await;
    let server = world.serve(SOON);
    let blocked = json!({"status": "pending", "started": false, "check_after_s": 1});
    world.answers("land-first", &blocked);
    world.project("code", headless()).await;
    world.add("code", "first", "초안").await;
    world.reached("land-first", 2).await;
    world.add("code", "second", "초안").await;
    assert_eq!(world.steps("code", "second").await, PASSED);
    world.lift("land-first.answer");
    assert_eq!(world.steps("code", "first").await, PASSED);
    world.close(server).await;
}

#[tokio::test]
async fn named_agent_stages_wait_for_resources_without_blocking_other_items_pg() {
    let mut world = World::with(|source| {
        source["projects"]["max_agent_runs"] = json!(2);
        source["projects"]["resources"]["land"] = json!(1);
        source["workspaces"]["lab"]["tools"]["land"]["resource"] = json!("land");
    })
    .await;
    let server = world.serve(SOON);
    for (i, project) in ["first", "next", "last"].into_iter().enumerate() {
        world
            .shaped(project, thread(), |body| {
                body["project"]["umbrella_issue"] = json!(100 + i);
                body["project"]["max_active_items"] = json!(1);
                body["pipeline"]["stages"] = json!([
                    {"id":"named","name":"자원 작업","optional":true,"limit":1,
                     "resource":"land","run":{"agent":"writer","brief":"만든다"},"outputs":{"doc":"data"}},
                    {"id":"plain","name":"일반 작업","optional":true,
                     "run":{"agent":"writer","brief":"만든다"},"outputs":{"doc":"data"}}
                ]);
            })
            .await;
    }
    world
        .shaped("tools", headless(), |body| {
            body["project"]["umbrella_issue"] = json!(103);
            body["pipeline"]["stages"] = json!([
                {"id":"land","name":"착지","run":{"tool":"land"},"outputs":{"main":"data"}}
            ]);
        })
        .await;
    let add = async |world: &World, project: &str, id: &str, skip: &str| {
        world
            .site
            .done(
                "POST",
                &format!("/projects/{project}/items"),
                json!({"id":id,"title":"초안","priority":"1","skip":[skip],
                    "acceptance":[{"id":"done","text":"된다"}]}),
            )
            .await;
    };
    let started = |run: &Value| run["state"] == "started";
    let ended = |run: &Value| run["state"] == "settled" && run["resource_held"] == false;

    add(&world, "first", "holder", "plain").await;
    let holder = world.turn().await;
    let held = world.until(&holder.run(), "run", started).await;
    assert_eq!(held["resource_held"], true);
    add(&world, "next", "waiter", "plain").await;
    let waiter = world.waits("next", "waiter", "resource").await;
    assert!(
        waiter["pending"]["text"].as_str().unwrap().contains("land"),
        "{waiter}"
    );
    let queued = world.runs(&waiter).await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0]["state"], "reserved");
    assert_eq!(queued[0]["resource_held"], false);
    assert!(world.quiet());

    add(&world, "next", "independent", "named").await;
    let independent = world.turn().await;
    assert_eq!(world.work(&independent).await["stage"]["id"], "plain");
    let running = world.until(&independent.run(), "run", started).await;
    assert!(running["resource"].is_null());
    assert_eq!(
        world.site.get(&holder.run()).await["run"]["state"],
        "started"
    );
    world
        .report(&holder, json!({"status":"failed","reason":"검사 실패"}))
        .await;
    world.leave(&holder).await;
    let failed = world.until(&holder.run(), "run", ended).await;
    assert_eq!(failed["outcome"], "failed");
    let waiter_path = format!("/project-runs/{}", queued[0]["id"].as_str().unwrap());
    world
        .until(&waiter_path, "run", |run| {
            run["state"] == "reserved" && run["evidence"]["waiting_resource"].is_null()
        })
        .await;
    assert!(world.quiet());
    world.write(&independent).await;
    world.status("next", "independent", "done").await;
    let successor = world.turn().await;
    assert_eq!(world.work(&successor).await["stage"]["id"], "named");
    assert_eq!(
        world.until(&successor.run(), "run", started).await["id"],
        queued[0]["id"]
    );

    world
        .report(
            &successor,
            json!({"status":"pending","started":false,"check_after_s":3600}),
        )
        .await;
    let deferred = world
        .until(&successor.run(), "run", |run| {
            run["check_after"].is_string()
        })
        .await;
    assert_eq!(deferred["resource_held"], true);
    world.answers("land-tool-job", &pending(json!({"job":1})));
    world.add("tools", "tool-job", "초안").await;
    let tool = world.waits("tools", "tool-job", "resource").await;
    assert!(tool["pending"]["text"].as_str().unwrap().contains("land"));
    assert!(world.calls("land-tool-job").is_empty());
    world
        .site
        .done(
            "POST",
            "/projects/next/stop",
            json!({"mode":"immediate","reason":"점검"}),
        )
        .await;
    let stopped = world.until(&successor.run(), "run", ended).await;
    assert_eq!(stopped["outcome"], "cancelled");
    world.reached("land-tool-job", 1).await;

    add(&world, "last", "after-tool", "plain").await;
    world.waits("last", "after-tool", "resource").await;
    assert!(world.quiet());
    world.answers(
        "land-tool-job",
        &json!({"status":"ok","outputs":{"main":1}}),
    );
    world.status("tools", "tool-job", "done").await;
    let last = world.turn().await;
    assert!(last.prompt.contains("after-tool"), "{}", last.prompt);
    world.write(&last).await;
    world.status("last", "after-tool", "done").await;
    world.close(server).await;
}

#[tokio::test]
async fn a_tool_that_breaks_leaves_its_last_words_and_is_tried_again_pg() {
    let world = World::open().await;
    let server = world.serve(SOON);
    world.file("land-fix.broken", "disk is full");
    world.project("code", headless()).await;
    world.add("code", "fix", "초안").await;
    let item = world.waits("code", "fix", "retry_after").await;
    let broken = world.runs(&item).await.pop().unwrap();
    let why = broken["evidence"]["error"].as_str().unwrap();
    assert!(why.ends_with("disk is full"), "{why}");
    let advance = async |minutes: i32| {
        sqlx::query(
            "UPDATE stage_runs SET reserved_at = reserved_at - make_interval(mins => $1),
                 started_at = started_at - make_interval(mins => $1),
                 settled_at = settled_at - make_interval(mins => $1)
             WHERE item_uid = $2",
        )
        .bind(minutes)
        .bind(item["uid"].as_str().unwrap().parse::<Uuid>().unwrap())
        .execute(&world.site.pool)
        .await
        .unwrap();
    };
    advance(2).await;
    let calls = world.called("land-fix", 2).await;
    let id = calls.last().unwrap()["runs"][0]["run_id"].as_str().unwrap();
    let again = world
        .until(&format!("/project-runs/{id}"), "run", |r| {
            r["outcome"] == "errored"
        })
        .await;
    drop(server);
    advance(2).await;
    let lines = item_lines(&world).await;
    let waiting = world.waits("code", "fix", "retry_after").await;
    let last = world.runs(&waiting).await.pop().unwrap();
    assert_eq!(last["id"], again["id"]);
    assert!(
        last["evidence"]["error"]
            .as_str()
            .unwrap()
            .contains("disk is full")
    );
    assert!(
        lines.is_empty(),
        "자동 재시도 대기 중에 채널에 알렸어요. {lines:?}"
    );
    world.lift("land-fix.broken");
    advance(4).await;
    let server = world.serve(SOON);
    let steps = world.steps("code", "fix").await;
    let whole = [&PASSED[..2], &["land errored"; 2], &PASSED[2..]].concat();
    assert_eq!(steps, whole);
    world.called("land-fix", 3).await;
    world.close(server).await;
}

#[tokio::test]
async fn a_tool_in_doubt_is_left_alone_and_a_stop_ends_it_even_unregistered_pg() {
    let world = World::open().await;
    let server = world.serve(SOON);
    let unsure = json!({"status": "exception", "reason": "주문이 들어갔는지 모릅니다"});
    world.answers("land-fix", &unsure);
    world.project("code", headless()).await;
    world.add("code", "fix", "초안").await;
    let question = world.question("code", "fix").await;
    let id = question["id"].as_str().unwrap();
    let shown = world.site.get(&format!("/project-runs/{id}")).await;
    assert!(
        shown["work"]["why"]
            .to_string()
            .contains("주문이 들어갔는지 모릅니다")
    );
    world.add("code", "probe", "초안").await;
    assert_eq!(world.steps("code", "probe").await, PASSED);
    world.called("land-fix", 1).await;

    let mut config = (*world.site.config).clone();
    let lab = config.workspaces.get_mut("lab").unwrap();
    lab.tools.remove("land").unwrap();
    install(config);
    let stop = json!({"mode": "immediate", "reason": "점검"});
    world.site.done("POST", "/projects/code/stop", stop).await;
    let stopped = |project: &Value| project["control"] == "stopped";
    world.until("/projects/code", "project", stopped).await;
    world.called("land-fix", 1).await;

    install((*world.site.config).clone());
    world.lift("land-fix.answer");
    let resume = json!({"reason": "끝"});
    world
        .site
        .done("POST", "/projects/code/resume", resume)
        .await;
    let ended = ["land cancelled"; 2];
    let whole = [&PASSED[..2], &ended, &PASSED[2..]].concat();
    assert_eq!(world.steps("code", "fix").await, whole);
    world.called("land-fix", 2).await;
    world.close(server).await;
}

#[tokio::test]
async fn a_resting_tool_is_followed_to_its_new_folder_while_the_project_stops_pg() {
    let one = |source: &mut Value| {
        source["projects"]["resources"]["land"] = json!(1);
        source["workspaces"]["lab"]["tools"]["land"]["resource"] = json!("land");
    };
    let world = World::with(one).await;
    let server = world.serve(SOON);
    world.answers("land-fix", &pending(json!({"deploy": 7})));
    world.project("code", headless()).await;
    world.add("code", "fix", "초안").await;
    world.reached("land-fix", 1).await;
    let stop = json!({"mode": "finish", "reason": "점검"});
    world.site.done("POST", "/projects/code/stop", stop).await;

    let folder = world.tools.path().join("moved");
    std::fs::create_dir(&folder).unwrap();
    let worker = world.tools.path().join("worker.py");
    std::fs::copy(worker, folder.join("worker.py")).unwrap();
    let mut config = (*world.site.config).clone();
    let lab = config.workspaces.get_mut("lab").unwrap();
    lab.tools_dir = folder.to_str().unwrap().to_owned();
    install(config);
    let stopped = |project: &Value| project["control"] == "stopped";
    world.until("/projects/code", "project", stopped).await;
    let steps = world.trace("code", "fix", "running").await;
    assert_eq!(steps, PASSED[..3]);
    let moved = world.called("moved/land-fix", 1).await;
    let run = &moved[0]["runs"][0];
    assert_eq!(
        (&run["resume"], &run["handle"]),
        (&json!(true), &json!({"deploy": 7}))
    );
    world.close(server).await;
}

#[tokio::test]
async fn a_run_past_its_time_is_questioned_once_and_may_still_finish_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    let timed = |body: &mut Value| body["pipeline"]["stages"][0]["timeout_min"] = json!(30);
    world.shaped("code", thread(), timed).await;
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    let started = |run: &Value| run["state"] == "started";
    let run = world.until(&turn.run(), "run", started).await;
    world.sql(OVERDUE, &run).await;
    let question = world.question("code", "fix").await;
    assert_eq!(
        (&question["kind"], &question["target_run_id"]),
        (&json!("triage"), &run["id"])
    );
    world.pass("code", "probe").await;
    world.write(&turn).await;
    let steps = world.steps("code", "fix").await;
    let whole = [&["make passed", "make superseded"][..], &PASSED[1..]].concat();
    assert_eq!(steps, whole);
    world.close(server).await;
}

#[tokio::test]
async fn an_agent_past_its_time_is_retried_once_by_the_owner_but_a_tool_is_not_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    let timed = |body: &mut Value| body["pipeline"]["stages"][0]["timeout_min"] = json!(30);
    let asked = async |pool: &sqlx::PgPool| {
        let asked = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM decision_requests");
        asked.fetch_one(pool).await.unwrap()
    };
    let refused = async |world: &World, turn: &Turn| {
        let answer = answer_limit(&world.site.pool, turn, "retry", "lab-agent").await;
        assert_eq!(answer.unwrap_err().context["reason"], "retry_refused");
    };
    let started = |run: &Value| run["state"] == "started";
    world.shaped("code", thread(), timed).await;
    world.add("code", "fix", "초안").await;
    let first = world.turn().await;
    let run = world.until(&first.run(), "run", started).await;
    world.sql(OVERDUE, &run).await;
    let owner = world.turn().await;
    world.answer_limit(&owner, "retry").await;
    let second = world.turn().await;
    assert_ne!(second.run(), first.run());
    assert_eq!(asked(&world.site.pool).await, 0);

    let run = world.until(&second.run(), "run", started).await;
    world.sql(OVERDUE, &run).await;
    let owner = world.turn().await;
    refused(&world, &owner).await;
    world.answer_limit(&owner, "escalate").await;
    let question = world.question("code", "fix").await;
    assert_eq!(question["target_run_id"], run["id"]);
    assert_eq!(asked(&world.site.pool).await, 1);

    world.flag("write-tool.hold");
    world.shaped("tools", headless(), timed).await;
    world.add("tools", "tool", "초안").await;
    let call = world.called("write-tool", 1).await;
    world
        .sql(OVERDUE, &json!({"id": call[0]["runs"][0]["run_id"]}))
        .await;
    let owner = world.turn().await;
    refused(&world, &owner).await;
    world.lift("write-tool.hold");
    world.close(server).await;
}

fn reviewer(body: &mut Value, by: Value) {
    body["pipeline"]["roles"]["reviewer"] = json!([by]);
    body["pipeline"]["stages"][1] = json!({
        "id": "check", "name": "검사", "judges": "make", "criteria": "acceptance",
        "run": {"agent": "reviewer", "brief": "제목의 말이 들어 있는지 본다"}});
}

fn codex_thread() -> Value {
    json!({"agent": "lab-agent", "provider": "codex"})
}

fn marks(pass: bool) -> Value {
    let mark = json!({"id": "done", "pass": pass, "reason": "빠졌습니다"});
    json!({"status": "ok", "criteria": [mark]})
}

async fn judge(world: &mut World) {
    let turn = world.turn().await;
    let work = world.work(&turn).await;
    assert_eq!(work["stage"]["id"], "check");
    let pass = work["item"]["title"] == "초안";
    let report = marks(pass);
    world.report_as("gpt-6.3-astra", &turn, report).await;
}

async fn report_commit(world: &World, turn: &Turn) {
    let mut report = world::built();
    let tree = turn.session.as_ref().unwrap().cwd.as_ref().unwrap();
    report["outputs"]["commit"] = json!(world::git(tree, "rev-parse HEAD"));
    world.report(turn, report).await;
}

async fn commit_review(world: &World, by: Value, writer: Value) {
    let judged = |body: &mut Value| {
        world::commits(body);
        reviewer(body, by);
    };
    world.channels(json!({"codex":"4343"})).await;
    world.shaped("code", writer, judged).await;
}

async fn check_commit(world: &mut World) {
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    report_commit(world, &turn).await;
    judge(world).await;
    assert_eq!(world.steps("code", "fix").await, PASSED);
}

#[tokio::test]
async fn commit_review_starts_without_an_evaluation_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    commit_review(&world, thread(), codex_thread()).await;
    let repo = world.repository();
    check_commit(&mut world).await;
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn commit_review_starts_after_a_failed_evaluation_pg() {
    let mut world = World::with(|source| {
        source["projects"]["judge_eval"] = json!({"min_samples": 5});
    })
    .await;
    let server = world.serve(SOON);
    commit_review(&world, world::codex(), thread()).await;
    let repo = world.repository();
    let mut built = world::built();
    let root = world.tools.path().join("repo");
    built["outputs"]["commit"] = json!(world::git(root, "rev-parse HEAD"));
    let sample = json!({
        "item": {"title": "초안", "acceptance": [{"id": "done", "text": "된다"}]},
        "reports": {"make": built}, "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": world::codex(), "samples": vec![sample; 5]});
    let evals = "/projects/code/evals";
    world.site.done("POST", evals, asked).await;
    for _ in 0..5 {
        judge(&mut world).await;
    }
    let result = world.until(evals, "evals", |list| !list[0].is_null()).await;
    assert_eq!(result[0]["payload"]["false_pass"], 5);
    check_commit(&mut world).await;
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn a_judge_sees_item_acceptance_but_answers_only_listed_criteria_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    world.channels(json!({"codex":"4343"})).await;
    let criteria = json!([{"id": "proof", "text": "완료 기준마다 코드나 시험 근거가 있다"}]);
    let acceptance = json!([
        {"id": "log", "text": "지우기 전에 지울 대상 목록을 로그로 남긴다"},
        {"id": "keep", "text": "보호된 파일은 남긴다"}
    ]);
    let judged = |body: &mut Value| {
        body["pipeline"]["roles"]["reviewer"] = json!([codex_thread()]);
        body["pipeline"]["stages"][1] = json!({
            "id": "check", "name": "검사", "judges": "make", "criteria": criteria,
            "run": {"agent": "reviewer", "brief": "근거를 확인한다"}});
    };
    world.shaped("code", thread(), judged).await;
    let sample = json!({
        "item": {"title": "정리", "body": "오래된 파일을 지운다", "acceptance": acceptance},
        "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "삭제"}}}},
        "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": codex_thread(), "samples": [sample]});
    world.site.done("POST", "/projects/code/evals", asked).await;
    let turn = world.turn().await;
    let work = world.work(&turn).await;
    assert_eq!(work["item"]["acceptance"], acceptance);
    assert_eq!(work["criteria"], criteria);
    let marks = work["submit"]["criteria"].as_array().unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0]["id"], "proof");
    world.report(&turn, work["submit"].clone()).await;
    world.close(server).await;
}

#[tokio::test]
async fn a_judge_works_only_after_its_evaluation_pg() {
    let rule = |source: &mut Value| {
        source["projects"]["judge_eval"] = json!({"min_samples": 6});
        source["projects"]["max_agent_runs"] = json!(2);
    };
    let mut world = World::with(rule).await;
    let server = world.serve(FALLBACK);
    world.channels(json!({"codex":"4343"})).await;
    let mut top = codex_thread();
    top["level"] = json!("top");
    let judged = |body: &mut Value| {
        body["project"]["max_active_items"] = json!(2);
        let pipeline = &mut body["pipeline"];
        pipeline["roles"]["reviewer"] = json!([codex_thread(), top]);
        pipeline["stages"][1] = json!({
            "id": "check", "name": "검사", "judges": "make", "criteria": "acceptance",
            "run": {"agent": "reviewer", "brief": "제목의 말이 들어 있는지 본다"},
            "skip_if": {"tool": "skip", "with": {"item": "typo"}}});
    };
    world.shaped("code", thread(), judged).await;
    world.pass("code", "typo").await;
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    world.write(&turn).await;

    let sample = |title: &str, expected: &str| {
        json!({
            "item": {"title": title, "acceptance": [{"id": "done", "text": "된다"}]},
            "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "초안"}}}},
            "expected": expected, "proof": {"judged_by": "user"}})
    };
    let evals = "/projects/code/evals";
    let asked = |samples: Vec<Value>| json!({"stage": "check", "candidate": codex_thread(), "samples": samples});
    let mut unproven = sample("초안", "pass");
    unproven["proof"] = json!({"closed_at": Utc::now()});
    let refused = world.site.send("POST", evals, asked(vec![unproven])).await;
    refused.refused(422, "sample_invalid");
    for (done, (caught, fooled, good)) in [(4, 0, 2), (3, 2, 6), (5, 0, 1)].into_iter().enumerate()
    {
        world.waits("code", "fix", "judge_not_evaluated").await;
        let samples = [
            vec![sample("제목", "fail"); caught],
            vec![sample("초안", "fail"); fooled],
            vec![sample("초안", "pass"); good],
        ];
        world
            .site
            .done("POST", evals, asked(samples.concat()))
            .await;
        for _ in 0..caught + fooled + good {
            judge(&mut world).await;
        }
        let listed = |evals: &Value| evals.as_array().unwrap().len() > done;
        let result = world.until(evals, "evals", listed).await[done]["payload"].take();
        assert_eq!(
            (&result["bad"], &result["false_pass"]),
            (&json!(caught + fooled), &json!(fooled))
        );
    }
    judge(&mut world).await;
    let steps = world.steps("code", "fix").await;
    let whole = [&["make passed", "check not_skipped"][..], &PASSED[1..]].concat();
    assert_eq!(steps, whole);
    world.called("skip-fix", 1).await;
    let runs = world.site.get("/project-runs?stage=land").await;
    assert_eq!(runs["runs"].as_array().unwrap().len(), 2);
    for id in ["first-review", "other-review"] {
        world.add("code", id, "초안").await;
    }
    let (one, two) = (world.turn().await, world.turn().await);
    for turn in [&one, &two] {
        world.write(turn).await;
        idle_session(&world, turn).await;
    }
    for turn in [world.turn().await, world.turn().await] {
        assert_eq!(world.work(&turn).await["stage"]["id"], "check");
        world.report(&turn, marks(true)).await;
    }
    for id in ["first-review", "other-review"] {
        assert_eq!(world.steps("code", id).await, whole);
    }
    let mut graded = asked(vec![sample("제목", "fail")]);
    graded["candidate"] = top.clone();
    world.site.done("POST", evals, graded).await;
    judge(&mut world).await;
    let listed = |evals: &Value| evals.as_array().unwrap().len() == 4;
    let result = world.until(evals, "evals", listed).await[3]["payload"].take();
    assert_eq!(result["candidate"]["level"], "top");
    let mut plain = asked(vec![sample("제목", "fail")]);
    plain["samples"][0]["item"]["level"] = json!("top");
    world.site.done("POST", evals, plain).await;
    judge(&mut world).await;
    let listed = |evals: &Value| evals.as_array().unwrap().len() == 5;
    let result = world.until(evals, "evals", listed).await[4]["payload"].take();
    assert_eq!(result["candidate"]["level"], Value::Null);
    world.close(server).await;
}

#[tokio::test]
async fn a_judge_whose_model_changed_stops_until_it_is_evaluated_again_pg() {
    let rule = |source: &mut Value| source["projects"]["judge_eval"] = json!({"min_samples": 5});
    let mut world = World::with(rule).await;
    let server = world.serve(SOON);
    let judged = |body: &mut Value| reviewer(body, thread());
    world.shaped("code", headless(), judged).await;
    let sample = json!({
        "item": {"title": "제목", "acceptance": [{"id": "done", "text": "된다"}]},
        "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "초안"}}}},
        "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": thread(), "samples": vec![sample; 5]});
    let mut db = world.site.pool.acquire().await.unwrap();
    let project = projects::find(&mut db, "code").await.unwrap();
    for _ in 0..200 {
        let (at, none) = (project.at(), json!({}));
        let old = projects::events::record(&mut db, at, "judge_evaluated", "server", none);
        old.await.unwrap();
    }
    drop(db);
    world.site.done("POST", "/projects/code/evals", asked).await;
    for _ in 0..5 {
        let turn = world.turn().await;
        world.report_as("model-a", &turn, marks(false)).await;
    }
    let passed = |evals: &Value| evals[200]["payload"]["agreement"] == 1.0;
    let evals = world.until("/projects/code/evals", "evals", passed).await;
    for (id, model) in [("same", "model-a"), ("changed", "model-b")] {
        world.add("code", id, "초안").await;
        let turn = world.turn().await;
        world.report_as(model, &turn, marks(true)).await;
        world.status("code", id, "done").await;
    }
    world.add("code", "next", "초안").await;
    world.waits("code", "next", "judge_not_evaluated").await;
    assert!(world.quiet());
    assert_eq!(evals.as_array().unwrap().len(), 201);
    assert_eq!(evals[200]["payload"]["model"], "model-a");
    world.close(server).await;
}

#[tokio::test]
async fn a_cancelled_sample_is_answered_and_stays_off_the_board_pg() {
    let world = World::open().await;
    world.channels(json!({"codex":"4343"})).await;
    let judged = |body: &mut Value| reviewer(body, codex_thread());
    world.shaped("code", thread(), judged).await;
    let sample = json!({
        "item": {"title": "제목", "acceptance": [{"id": "done", "text": "된다"}]},
        "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "초안"}}}},
        "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": codex_thread(), "samples": [sample]});
    let asked = world.site.done("POST", "/projects/code/evals", asked).await;
    let id = format!("eval-{}-0", &asked["batch"].as_str().unwrap()[..8]);
    let shown = world.site.get(&format!("/projects/code/items/{id}")).await;
    assert_eq!(shown["item"]["id"], json!(id));
    assert_eq!(shown["item"]["eval"], Value::Null);
    let path = format!("/projects/code/items/{id}/actions");
    let cancel = json!({"action": "cancel", "reason": "그만 잰다"});
    let reply = world.site.send("POST", &path, cancel).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.json());
    assert_eq!(reply.json()["item"]["status"], "cancelled");
    assert_eq!(reply.json()["item"]["eval"], Value::Null);
    let listed = world.site.get("/projects/code/items").await;
    assert_eq!(listed["items"], json!([]));
    let project = world.site.get("/projects/code").await;
    assert_eq!(project["project"]["counts"]["total"], 0);
    world.site.close().await;
}

#[tokio::test]
async fn an_issue_is_a_good_sample_only_after_a_quiet_week_pg() {
    let world = World::open().await;
    world.channels(json!({"codex":"4343"})).await;
    let judged = |body: &mut Value| reviewer(body, codex_thread());
    world.shaped("code", thread(), judged).await;
    let (now, long_ago) = (Utc::now(), Utc::now() - TimeDelta::days(8));
    let (issue, none) = (json!(7), Value::Null);
    for (status, issue, proof) in [
        (
            422,
            &issue,
            json!({"closed_at": now, "reopened": true, "follow_ups": ["#8"], "judged_by": ""}),
        ),
        (422, &issue, json!({"judged_by": "user"})),
        (
            422,
            &issue,
            json!({"closed_at": long_ago, "follow_ups": ["#8"]}),
        ),
        (422, &none, json!({"judged_by": " "})),
        (422, &none, json!({"judged_by": "user", "reopened": true})),
        (201, &issue, json!({"closed_at": long_ago})),
        (201, &none, json!({"judged_by": "user"})),
    ] {
        let sample = json!({
            "item": {"title": "초안", "repo": "owner/repo", "issue_number": issue,
                     "acceptance": [{"id": "done", "text": "된다"}]},
            "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "초안"}}}},
            "expected": "pass", "proof": proof});
        let asked = json!({"stage": "check", "candidate": codex_thread(), "samples": [sample]});
        let reply = world.site.send("POST", "/projects/code/evals", asked).await;
        let said = reply.json();
        assert_eq!(reply.status.as_u16(), status, "{issue} {proof}: {said}");
        if status == 422 {
            reply.refused(status, "sample_invalid");
        }
    }
    world.site.close().await;
}

#[tokio::test]
async fn a_project_asks_only_in_a_channel_that_sits_in_a_category_pg() {
    let mut world = World::open().await;
    let mut site = super::super::Site::from(&world.site.state);
    site.bots = Some(world.bots());
    let create = axum::routing::post(super::super::create);
    world.site.app = Router::new().route("/projects", create).with_state(site);
    let asks = |agent: &str| {
        let mut body = draft(agent, headless());
        body["project"]["decision_agent"] = json!(agent);
        body
    };
    let refused = world.site.send("POST", "/projects", asks("loose")).await;
    let refused = refused.refused(422, "decision_target_missing");
    assert_eq!(refused["context"]["decision_agent"], "loose");
    let made = world
        .site
        .done("POST", "/projects", asks("lab-agent"))
        .await;
    assert_eq!(made["project"]["decision_agent"], "lab-agent");
    world.site.close().await;
}

#[tokio::test]
async fn an_agent_stores_a_file_and_asks_first_from_the_command_line_pg() {
    let world = World::open().await;
    world.project("code", headless()).await;
    world.add("code", "fix", "초안").await;
    let page = world.file("page.html", "<p>시안</p>");
    let line = format!("agentdesk project artifact put --agent lab-agent --media text/html {page}");
    let (status, stored) = world.cli(&line).await;
    assert_eq!(status, 200, "{stored}");
    let path = stored["artifact"]["hash"].as_str().unwrap();
    let path = format!("/project-artifacts/{path}");
    let found = world
        .site
        .raw(Method::GET, &path, false, Body::empty())
        .await;
    assert_eq!(found.bytes, "<p>시안</p>".as_bytes());
    assert_eq!(found.headers[header::CONTENT_TYPE], "text/html");

    let question = json!({"question": "어느 쪽으로 갈까요?", "options": [
        {"key": "a", "label": "첫째"}, {"key": "b", "label": "둘째"}]});
    let question = world.file("ask.json", &question.to_string());
    let ask = |stage: &str| {
        format!("agentdesk project ask code fix --stage {stage} --agent lab-agent {question}")
    };
    let (status, refused) = world.cli(&ask("nowhere")).await;
    assert_eq!(
        (status, &refused["context"]["reason"]),
        (422, &json!("stage_not_waiting"))
    );
    let stop = json!({"mode": "finish", "reason": "점검"});
    let stopped = world.site.done("POST", "/projects/code/stop", stop).await;
    assert_eq!(stopped["project"]["control"], "stopped");
    let (status, refused) = world.cli(&ask("make")).await;
    assert_eq!(world.site.get("/project-runs").await["runs"], json!([]));
    assert_eq!(
        (status, &refused["context"]["reason"]),
        (409, &json!("stage_not_ready"))
    );
    let resume = json!({"reason": "끝"});
    world
        .site
        .done("POST", "/projects/code/resume", resume)
        .await;
    let (status, asked) = world.cli(&ask("make")).await;
    assert_eq!(status, 200, "{asked}");
    let server = world.serve(FALLBACK);
    let question = world.question("code", "fix").await;
    assert_eq!(question["id"], asked["run"]["id"]);
    assert!(world.calls("write-fix").is_empty());
    world.decide(&question, Some("b")).await;
    let steps = world.steps("code", "fix").await;
    assert_eq!(steps, [&["make granted"][..], &PASSED].concat());
    let calls = world.called("write-fix", 1).await;
    assert_eq!(reasons(&calls[0]["runs"][0]), ["둘째"]);
    world.close(server).await;
}

#[tokio::test]
async fn workspace_ops_alerts_are_opt_in_and_durable_pg() {
    use crate::domain::ids::ChannelId;
    use crate::server::maintenance::check_ops_alerts;
    use crate::services::channel_roles::config_projection::remember_channel_name;
    use crate::services::chat::queue::retained_notice;
    use crate::services::chat::status::register_inject_runtime_for_provider;
    use crate::services::cluster::node_registry::ClusterRuntime;
    use crate::services::turn_orchestrator::{
        queued_head::root_test_support::human, test_support::admit_v2_fixture,
    };
    use adk_runtime::services::observability::ops_alerts;
    use tokio::time;
    use tracing_subscriber::layer::SubscriberExt;

    let mut world = World::open().await;
    let bots = world.bots();
    let pool = &world.site.pool.clone();
    let notice = "INSERT INTO message_outbox(target, content, bot, source)
                  VALUES ('channel:4343', 'private test input', 'codex', 'retained_input_notice')";
    sqlx::query(notice).execute(pool).await.unwrap();
    let disabled = sqlx::PgPool::connect_lazy("postgres://fixture@127.0.0.1/unused").unwrap();
    disabled.close().await;
    check_ops_alerts(
        &disabled,
        None,
        &ClusterRuntime::test_node("local", true),
        || panic!("disabled check"),
    )
    .await
    .unwrap();
    assert!(world.quiet());

    let mut config = (*world.site.config).clone();
    let lab = config.workspaces.get_mut("lab").unwrap();
    lab.ops_alerts = true;
    lab.decision_agent = "lab-agent".into();
    let mut duplicate = config.clone();
    duplicate
        .workspaces
        .insert("other".into(), config.workspaces["lab"].clone());
    assert!(
        crate::config::validate_config(&duplicate)
            .unwrap_err()
            .to_string()
            .contains("ops_alerts")
    );
    install(config);
    let start = Utc::now();
    let registry = crate::services::chat::outbound::registry::new_registry();
    let channel = ChannelId::new(7_438_000_000_002_100);
    adk_chat::services::chat::session_runtime::remember_thread_parent_for_tests(
        channel,
        ChannelId::new(4343),
    );
    remember_channel_name(ChannelId::new(4343), "일감");
    remember_channel_name(channel, "점검 @스레드 API_KEY=private-sample");
    let provider = crate::domain::provider::ProviderKind::Antigravity;
    let shared = register_inject_runtime_for_provider(
        &registry,
        &[channel.get()],
        Some(pool.clone()),
        provider.clone(),
    )
    .await;
    shared.bot_connected.store(true, Ordering::Release);
    let clock = |seconds| start + TimeDelta::seconds(seconds);
    let on_node = async |name: &str, seconds, leader| {
        let node = ClusterRuntime::test_node(name, leader);
        check_ops_alerts(pool, Some((&registry, bots.as_ref())), &node, || {
            clock(seconds)
        })
        .await
    };
    let tick = async |seconds, leader| on_node("local", seconds, leader).await.unwrap();
    tick(0, true).await;
    assert!(world.quiet());
    sqlx::query(notice).execute(pool).await.unwrap();
    let test = ChannelId::new(channel.get() + 1);
    remember_channel_name(test, "lab-e2e");
    retained_notice::provider_exit(pool, "claude", test.get(), "test-only", INTERRUPTED_MARK)
        .await
        .unwrap();
    retained_notice::pending_unproven(pool, channel.get(), "held")
        .await
        .unwrap();
    let cold = ChannelId::new(channel.get() + 2);
    let unknown = ChannelId::new(channel.get() + 3);
    let synthetic = ChannelId::new(channel.get() + 4);
    let missing = ChannelId::new(channel.get() + 5);
    sqlx::query(
        "INSERT INTO message_outbox(target,content,bot,source,created_at)
                 VALUES ($1, 'private', 'claude', 'retained_input_notice', $2)",
    )
    .bind(format!("channel:{missing}"))
    .bind(start)
    .execute(pool)
    .await
    .unwrap();
    remember_channel_name(synthetic, &format!("lab-e2e-t{synthetic}"));
    for id in [cold, unknown, synthetic] {
        retained_notice::provider_exit(pool, "claude", id.get(), &id.to_string(), INTERRUPTED_MARK)
            .await
            .unwrap();
    }
    tick(1, false).await;
    assert!(world.quiet());
    {
        let _scope = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(ops_alerts::error_layer()),
        );
        for id in [cold, unknown, missing] {
            ops_alerts::held_input(id.get(), 810000000004, 120, &"Modal");
        }
        let worker = ClusterRuntime::test_node("worker", false);
        check_ops_alerts(pool, None, &worker, || start)
            .await
            .unwrap();
    }
    tick(2, true).await;
    tick(3, true).await;
    let posts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM message_outbox
         WHERE reason_code='workspace_ops_alert' OR content LIKE '%dcserver.stdout.log%'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(posts, 0);
    let delivered = world.turn().await;
    assert_eq!((delivered.parent, delivered.channel), (4242, 4242));
    assert!(
        !delivered.prompt.contains("810000000004"),
        "{}",
        delivered.prompt
    );
    assert_eq!(delivered.prompt.matches("전달하지 못한").count(), 1);
    assert!(delivered.prompt.contains(" KST") && !delivered.prompt.contains(" UTC"));
    assert!(delivered.prompt.contains("대기열") && delivered.prompt.contains("자동"));
    assert!(!delivered.prompt.contains("private") && !delivered.prompt.contains(&test.to_string()));
    assert!(delivered.prompt.contains("경로를 적지 마세요") && delivered.prompt.contains("지시"));
    assert!(world.quiet());

    assert!(!delivered.prompt.contains("답하는 도중"));
    world.leave(&delivered).await;
    adk_chat::services::chat::session_runtime::remember_thread_parent_for_tests(cold, test);
    remember_channel_name(cold, "스레드");
    remember_channel_name(unknown, "운영");
    tick(4, true).await;
    let resolved = world.turn().await;
    assert!(resolved.prompt.contains(&unknown.to_string()));
    assert!(
        resolved
            .prompt
            .lines()
            .any(|line| line.contains("worker") && line.contains("810000000004"))
    );
    assert!(!resolved.prompt.contains(&cold.to_string()));
    world.leave(&resolved).await;
    use crate::services::chat::agy_delivery::{LiveReplay, TurnLease};
    use crate::services::tui_o::{ownership, store::agy_delivery::TurnKey};
    let gate = ownership::gate(provider.as_str());
    let execution = uuid::Uuid::new_v4();
    LiveReplay::reserve_for_test(
        &crate::config::runtime_root().unwrap(),
        &gate,
        gate.acquired(),
        TurnLease {
            key: TurnKey {
                destination: channel.into(),
                id: std::num::NonZeroU64::new(
                    crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 30,
                )
                .unwrap(),
                nonce: uuid::Uuid::new_v4(),
            },
            revision: std::num::NonZeroU64::MIN,
        },
        (execution, &[], None),
    );
    assert!(
        adk_chat::services::chat::mailbox_try_start_turn_kinded(
            &shared,
            channel,
            Arc::new(crate::services::provider::CancelToken::new()),
            crate::domain::ids::UserId::new(7),
            crate::domain::ids::MessageId::new(30),
            crate::services::turn_orchestrator::ActiveTurnKind::Background,
        )
        .await
    );
    assert!(crate::services::chat::agy_delivery::custody_open(
        channel.get()
    ));
    tick(5, true).await;
    assert!(world.quiet());

    let mailbox = shared.mailbox(channel);
    let persistence =
        adk_chat::services::chat::queue_dispatch::persistence_context(&shared, &provider, channel);
    let enqueue = async |id| {
        admit_v2_fixture(&mailbox, channel, human(id, 7, "waiting"), &persistence)
            .await
            .unwrap();
    };
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let routine = crate::services::turn_orchestrator::test_support::queue_item(
        channel.get(),
        34,
        7,
        1,
        "scheduled",
    );
    mailbox
        .v2_admit_ticket_with_context(
            routine,
            "fixture-34".into(),
            json!({"origin":"headless","metadata":{"routine_id":"scheduled"}}),
        )
        .await
        .unwrap();
    tick(6, true).await;
    enqueue(31).await;
    tick(60, false).await;
    enqueue(32).await;
    tick(299, true).await;
    assert!(world.quiet());
    tick(300, true).await;
    let unresolved = world.turn().await;
    assert!(unresolved.prompt.contains("810000000004"));
    assert!(
        unresolved.prompt.contains(&missing.to_string()) && !unresolved.prompt.contains("private")
    );
    world.leave(&unresolved).await;
    tick(359, false).await;
    assert!(
        world.quiet(),
        "a routine by itself must not start the five-minute clock"
    );
    tick(361, false).await;
    tick(420, false).await;
    let first = world.turn().await;
    world.leave(&first).await;
    assert!(first.prompt.contains("점검 ＠스레드") && !first.prompt.contains("private-sample"));
    assert!(first.prompt.contains(" KST"));
    assert!(world.quiet());

    let pending = &shared.restart.restart_pending;
    pending.store(true, Ordering::Release);
    tick(480, false).await;
    pending.store(false, Ordering::Release);
    tick(490, false).await;
    assert!(world.quiet(), "10초 만에 끝난 재시작을 알렸습니다");

    crate::logging::test_capture::pin_callsite_interest();
    for at in [600, 660] {
        use tracing_subscriber::Layer as _;
        let subscriber = tracing_subscriber::registry().with(
            ops_alerts::error_layer().with_filter(tracing_subscriber::filter::LevelFilter::ERROR),
        );
        let _scope = tracing::subscriber::set_default(subscriber);
        tracing::warn!(target: "sample", "ignore");
        tracing::error!(target: "sample::outbox", "ignore");
        if at == 600 {
            tracing::error!(target: "sample", "private 1 /tmp/first abcdef123456 'one'");
            tracing::error!(target: "moved", "private 1 /tmp/first abcdef123456 'one'");
        } else {
            tracing::error!(target: "renamed", "private 2 /tmp/second ffffff123456 'two'");
        }
        tick(at, true).await;
    }
    let turn = world.turn().await;
    world.leave(&turn).await;
    let errors = turn.prompt;
    assert_eq!(errors.matches("새 오류").count(), 1);
    assert_eq!(errors.matches(" KST").count(), 2);
    assert!(errors.contains("sample") && errors.contains("moved") && errors.contains("2건"));
    assert!(!errors.contains("private") && !errors.contains("outbox"));
    assert!(world.quiet());

    for id in [31, 32] {
        mailbox
            .cancel_queued_primary_message(
                crate::domain::ids::MessageId::new(id),
                persistence.clone(),
            )
            .await;
    }
    tick(720, false).await;
    assert!(world.quiet());
    enqueue(33).await;
    tick(780, false).await;
    tick(1079, false).await;
    assert!(world.quiet());
    tick(1080, false).await;
    tick(1100, false).await;
    let second = world.turn().await;
    world.leave(&second).await;
    assert!(second.prompt.contains("점검 ＠스레드"));
    assert_ne!(first.origin, second.origin);
    assert!(world.quiet());

    for (total, shown, ticks) in [(25, 25, [1110, 1120]), (26, 24, [1140, 1200])] {
        sqlx::query(
            "INSERT INTO message_outbox(target,content,bot,source)
             SELECT 'channel:4343','input','codex','retained_input_notice' FROM generate_series(1,$1)",
        )
        .bind(total)
        .execute(pool)
        .await
        .unwrap();
        for at in ticks {
            tick(at, true).await;
        }
        let turn = world.turn().await;
        world.leave(&turn).await;
        assert_eq!(turn.prompt.matches("<#4343>").count(), shown, "{total}건");
        if total == 25 {
            assert!(!turn.prompt.contains("추가 운영 알림"));
        } else {
            assert!(turn.prompt.contains("추가 운영 알림 2건"));
        }
        assert!(world.quiet());
    }

    for at in [1260, 1560] {
        if at == 1560 {
            retained_notice::provider_exit(pool, "codex", 4343, "interrupted", INTERRUPTED_MARK)
                .await
                .unwrap();
        }
        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(
                crate::test_support::wait::await_within(pool.acquire(), WAIT_CAP)
                    .await
                    .unwrap(),
            );
        }
        tokio::join!(biased; tick(at, true), async move {
            time::pause();
            time::advance(Duration::from_secs(2)).await;
            time::resume();
            drop(held);
        });
    }
    let turn = world.turn().await;
    world.leave(&turn).await;
    let latest = turn.prompt;
    let exit = "답하는 도중 AI가 종료돼 답을 끝내지 못했습니다. <#4343>";
    assert_eq!(
        (
            latest.matches("db_slow").count(),
            latest.matches(exit).count()
        ),
        (1, 1),
        "{latest}"
    );
    assert!(world.quiet());
    pending.store(true, Ordering::Release);
    for seconds in [1620, 1920] {
        on_node("worker", seconds, false).await.unwrap();
        assert!(world.quiet(), "처음부터 있던 사유를 알렸습니다");
    }
    for begin in [1980, 3240] {
        for elapsed in [-10, 0, 299, 300, 360, 1200] {
            pending.store(elapsed >= 0, Ordering::Release);
            let seconds = begin + elapsed;
            for name in ["local", "worker"] {
                on_node(name, seconds, false).await.unwrap();
                if elapsed == 300 {
                    let restart = world.turn().await;
                    assert_eq!(restart.prompt.matches("restart_pending").count(), 1);
                    assert!(restart.prompt.contains(&format!("> {name} ·")));
                    let local = clock(seconds) + TimeDelta::hours(9);
                    let expected = local.format("%F %T KST").to_string();
                    assert!(restart.prompt.contains(&expected));
                    world.leave(&restart).await;
                }
                assert!(world.quiet(), "{name} +{elapsed}s");
            }
        }
    }
    world.site.close().await;
}

pub(super) async fn ops_world(provider: &str) -> World {
    for id in [4343, 4344, 4345] {
        crate::services::channel_roles::config_projection::remember_channel_name(
            crate::domain::ids::ChannelId::new(id),
            "일감",
        );
    }
    let world = World::with(|s| {
        s["workspaces"]["lab"]["ops_alerts"] = json!(true);
        s["workspaces"]["lab"]["decision_agent"] = json!("lab-agent");
    })
    .await;
    sqlx::query("UPDATE agents SET provider=$1 WHERE id='lab-agent'")
        .bind(provider)
        .execute(&world.site.pool)
        .await
        .unwrap();
    world
}

pub(super) async fn check_waits(world: &World, now: DateTime<Utc>) {
    use crate::server::maintenance::check_ops_alerts;
    use crate::services::cluster::node_registry::ClusterRuntime;
    let bots = world.bots();
    let registry = crate::services::chat::outbound::registry::new_registry();
    let node = ClusterRuntime::test_node("local", true);
    check_ops_alerts(
        &world.site.pool,
        Some((&registry, bots.as_ref())),
        &node,
        || now,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn project_wait_owner_keeps_time_across_full_seats_and_reports_only_actionable_items_pg() {
    use crate::db::projects::runs;
    use crate::domain::pipeline::WaitReason;
    use crate::services::chat::queue::retained_notice;
    let mut world = ops_world("claude").await;
    world.channels(json!({"codex": "4343"})).await;
    world
        .shaped("code", thread(), |draft| {
            draft["pipeline"]["roles"]["writer"] = json!([thread(), codex_thread()]);
        })
        .await;
    let path = "/projects/code/items/";
    let mut start = None;
    for i in 0..=27 {
        let id = format!("work-{i:02}");
        world.add("code", &id, "초안").await;
        let path = format!("{path}{id}");
        let uid = world.site.get(&path).await["item"]["uid"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        for &seat in if i < 2 {
            &[true, false, true][..]
        } else {
            &[true][..]
        } {
            let slot = runs::Seat {
                only: None,
                seat,
                pick: None,
                load: &|_, _, by| {
                    if i == 0 && by.provider == "claude" {
                        Err(WaitReason::AgentRunsFull)
                    } else {
                        Err(WaitReason::ProviderPaused)
                    }
                },
            };
            runs::plan(
                &world.site.pool,
                &world.site.config.workspaces,
                uid,
                slot,
                "server",
            )
            .await
            .unwrap();
            let wait = &world.site.get(&path).await["item"]["status_reason"]["waiting"][0];
            if i == 0 {
                assert_eq!(wait["reason"], "agent_runs_full");
            } else if i == 1 {
                assert_eq!(wait["reason"], "provider_paused");
                let at = wait["since"].as_i64().unwrap();
                assert_eq!(*start.get_or_insert(at), at);
            }
        }
    }
    let start = DateTime::from_timestamp_micros(start.unwrap()).unwrap();
    check_waits(&world, start + TimeDelta::seconds(299)).await;
    assert!(world.quiet());
    let mut seen = String::new();
    let retry_at = Utc::now() + TimeDelta::minutes(6);
    for now in [
        start + TimeDelta::seconds(300),
        retry_at,
        Utc::now() + TimeDelta::minutes(7),
    ] {
        check_waits(&world, now).await;
        let mut turn = world.turn().await;
        if now == retry_at {
            world.finish_turn(&turn, TerminalOutcome::Failed).await;
            for id in [4344, 4345] {
                retained_notice::provider_exit(
                    &world.site.pool,
                    "claude",
                    id,
                    &id.to_string(),
                    INTERRUPTED_MARK,
                )
                .await
                .unwrap();
            }
            check_waits(&world, now).await;
            turn = world.turn().await;
            assert_eq!(turn.prompt.matches("work-").count(), 24);
            assert!(turn.prompt.contains("추가 운영 알림 2건"));
        }
        seen.push_str(&turn.prompt);
        world.leave(&turn).await;
    }
    assert!(!seen.contains("work-00"), "{seen}");
    for i in 1..=27 {
        assert_eq!(seen.matches(&format!("work-{i:02}")).count(), 1, "{seen}");
    }
    check_waits(&world, Utc::now() + TimeDelta::minutes(8)).await;
    assert!(world.quiet());
    world.site.close().await;
}

#[tokio::test]
async fn project_wait_owner_reports_a_lost_assigned_node_once_pg() {
    let mut world = ops_world("claude").await;
    world.project("code", thread()).await;
    world.add("code", "lost", "초안").await;
    let mut config = (*world.site.config).clone();
    config.workspaces.get_mut("lab").unwrap().nodes = vec!["there".into()];
    world.node = "there";
    let worker = tick_engine(&world, Some(world.bots()));
    worker.tick(&config).await.unwrap();
    worker.tick(&config).await.unwrap();
    assert_eq!(
        item_runs(&world, "code", "lost").await[0]["node_id"],
        "there"
    );
    world.node = "here";
    let leader = tick_engine(&world, Some(world.bots()));
    leader.tick(&config).await.unwrap();
    sqlx::query("INSERT INTO worker_nodes (instance_id, hostname) VALUES ('there', '작업용 컴퓨터') ON CONFLICT (instance_id) DO UPDATE SET hostname=EXCLUDED.hostname")
        .execute(&world.site.pool).await.unwrap();
    let item = world.site.get("/projects/code/items/lost").await["item"].take();
    assert_eq!(
        item["pending"]["text"],
        "작업용 컴퓨터 꺼져 있음 · 구현 단계"
    );
    assert_ne!(item["status"], "failed");
    let now = Utc::now();
    check_waits(&world, now + TimeDelta::minutes(4)).await;
    assert!(world.quiet());
    check_waits(&world, now + TimeDelta::minutes(5)).await;
    let turn = world.turn().await;
    assert!(turn.prompt.contains("lost"), "{}", turn.prompt);
    world.leave(&turn).await;
    leader.tick(&config).await.unwrap();
    check_waits(&world, now + TimeDelta::minutes(6)).await;
    assert!(world.quiet());
    world.site.close().await;
}

async fn held_alert_prompt(world: &mut World) -> String {
    use crate::server::maintenance::check_ops_alerts;
    use crate::services::chat::queue::retained_notice::provider_exit;
    use crate::services::cluster::node_registry::ClusterRuntime;

    let pool = &world.site.pool;
    provider_exit(pool, "claude", 4344, "control", INTERRUPTED_MARK)
        .await
        .unwrap();
    let bots = world.bots();
    let registry = crate::services::chat::outbound::registry::new_registry();
    let gateway = ClusterRuntime::test_node("gateway", true);
    check_ops_alerts(pool, Some((&registry, bots.as_ref())), &gateway, Utc::now)
        .await
        .unwrap();
    world.turn().await.prompt
}

#[tokio::test]
async fn workspace_ops_alerts_count_time_across_retries_pg() {
    use crate::domain::ids::ChannelId;
    use crate::server::maintenance::check_ops_alerts;
    use crate::services::channel_roles::config_projection::remember_channel_name;
    use crate::services::chat::queue::input_owner::{
        drive::{Drive, test_clock, wake},
        refusal::{Cause, Failure, NoKey, Refusal},
    };
    use crate::services::cluster::node_registry::ClusterRuntime;
    use crate::services::turn_orchestrator::{
        ChannelMailboxHandle, ChannelMailboxRegistry, RetryWaitCause,
        queued_head::root_test_support::{ctx, human},
        test_support::admit_v2_fixture,
    };
    use crate::test_support::wait::await_within;
    use adk_runtime::services::observability::ops_alerts;
    use tokio::time;
    use tracing_subscriber::layer::SubscriberExt;

    let mut world = ops_world("claude").await;
    let channel = ChannelId::new(7_438_000_000_002_200);
    remember_channel_name(channel, "일감");
    let mailbox = ChannelMailboxRegistry::default().handle(channel);
    admit_v2_fixture(&mailbox, channel, human(810000000005, 7, "waiting"), &ctx())
        .await
        .unwrap();
    let _scope = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(ops_alerts::error_layer()),
    );
    let (attempt, mut attempts) = tokio::sync::mpsc::unbounded_channel();
    time::pause();
    let start = time::Instant::now();
    let epoch = Utc::now().timestamp_millis() as u64;
    test_clock::pin(channel.get(), epoch);
    let drive = |mailbox: ChannelMailboxHandle| {
        let attempt = attempt.clone();
        Arc::new(Drive {
            shutdown: None,
            notice: None,
            settled: None,
            mailbox: mailbox.clone(),
            channel: channel.get(),
            handoff: Arc::new(move |front| {
                let (actor, attempt) = (mailbox.clone(), attempt.clone());
                Box::pin(async move {
                    let now = epoch + start.elapsed().as_millis() as u64;
                    actor
                        .v2_request(move |slot| {
                            let owner = slot.as_mut().ok_or("no owner")?;
                            owner
                                .claim_turn(front.1.message_id, &front)
                                .ok_or("no grant")?;
                            let claim = (&front, owner.claim_number());
                            owner.enter_retry_wait_claimed(claim, RetryWaitCause::AcpSetup, now)
                        })
                        .await?;
                    let _ = attempt.send(());
                    Err(Failure::veto(NoKey::new(Cause::AcpSetup, "setup")))
                })
            }),
        })
    };
    wake(drive(mailbox));
    for _ in 0..3 {
        await_within(attempts.recv(), Duration::from_secs(65))
            .await
            .unwrap();
    }
    await_within(attempts.recv(), Duration::from_secs(125))
        .await
        .unwrap();
    time::resume();
    let worker = ClusterRuntime::test_node("worker", false);
    let pool = world.site.pool.clone();
    let check = async || {
        check_ops_alerts(&pool, None, &worker, Utc::now)
            .await
            .unwrap();
    };
    check().await;
    for _ in 0..2 {
        let _scope = tracing::subscriber::set_default(
            tracing_subscriber::registry().with(ops_alerts::error_layer()),
        );
        let mailbox = ChannelMailboxRegistry::default().handle(channel);
        mailbox.v2_ensure_channel(&ctx(), channel).await.unwrap();
        time::pause();
        wake(drive(mailbox));
        time::sleep(Duration::from_secs(300)).await;
        time::resume();
        check().await;
    }
    let _scope = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(ops_alerts::error_layer()),
    );
    ops_alerts::released_input(channel.get(), true);
    check().await;
    ops_alerts::held_input(
        channel.get(),
        810000000005,
        120,
        &Refusal::BeforeKey(Cause::AcpSetup),
    );
    check().await;
    let prompt = held_alert_prompt(&mut world).await;
    assert_eq!(prompt.matches("810000000005").count(), 2, "{prompt}");
    world.site.close().await;
}

#[tokio::test]
async fn workspace_ops_alerts_keep_one_notice_when_held_message_changes_pg() {
    held_thread_alerts(true).await;
}

#[tokio::test]
async fn workspace_ops_alerts_report_each_held_input_once_pg() {
    held_thread_alerts(false).await;
}

async fn held_thread_alerts(continuous: bool) {
    use crate::domain::ids::{ChannelId, MessageId};
    use crate::server::maintenance::check_ops_alerts;
    use crate::services::chat::queue::input_owner::{
        drive::{Drive, wake},
        refusal::{Cause, Failure, NoKey},
    };
    use crate::services::cluster::node_registry::ClusterRuntime;
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry,
        queued_head::root_test_support::{ctx, human},
        test_support::admit_v2_fixture,
    };
    use crate::test_support::wait::await_within;
    use adk_runtime::services::{observability::ops_alerts, session_notice::public_input};
    use tokio::time;
    use tracing_subscriber::{Layer, filter::LevelFilter, layer::SubscriberExt};

    let mut world = ops_world("claude").await;
    let pool = &world.site.pool.clone();
    let channel = ChannelId::new(4343);
    for (id, cause, node, reopen, release) in [
        (810000000001, Cause::TurnRunning, "worker", false, true),
        (810000000002, Cause::Modal, "worker", false, false),
        (810000000002, Cause::Modal, "gateway", true, false),
        (810000000002, Cause::Modal, "gateway", true, false),
        (810000000002, Cause::AcpSetup, "gateway", true, !continuous),
        (810000000003, Cause::Modal, "gateway", false, true),
    ] {
        let _scope = tracing::subscriber::set_default(
            tracing_subscriber::registry()
                .with(ops_alerts::error_layer().with_filter(LevelFilter::ERROR)),
        );
        let mailbox = ChannelMailboxRegistry::default().handle(channel);
        if reopen {
            mailbox.v2_ensure_channel(&ctx(), channel).await.unwrap();
        } else {
            admit_v2_fixture(
                &mailbox,
                channel,
                human(id, 7, "private-queue-content"),
                &ctx(),
            )
            .await
            .unwrap();
        }
        if continuous && id == 810000000003 {
            let removed = mailbox
                .cancel_queued_primary_message(MessageId::new(810000000002), ctx())
                .await;
            assert!(removed.removed.is_some());
        }
        let (attempt, mut attempts) = tokio::sync::mpsc::unbounded_channel();
        let actor = mailbox.clone();
        time::pause();
        wake(Arc::new(Drive {
            shutdown: None,
            notice: None,
            settled: None,
            mailbox: mailbox.clone(),
            channel: channel.get(),
            handoff: Arc::new(move |front| {
                let (actor, attempt) = (actor.clone(), attempt.clone());
                Box::pin(async move {
                    actor
                        .v2_request(move |slot| slot.as_mut().unwrap().hold_front(&front))
                        .await?;
                    let _ = attempt.send(());
                    Err(Failure::veto(NoKey::new(cause, "private-queue-content")))
                })
            }),
        }));
        await_within(attempts.recv(), WAIT_CAP).await.unwrap();
        await_within(attempts.recv(), WAIT_CAP).await.unwrap();
        time::advance(Duration::from_secs(121)).await;
        await_within(attempts.recv(), WAIT_CAP).await.unwrap();
        time::resume();
        if release {
            mailbox
                .cancel_queued_primary_message(MessageId::new(id), ctx())
                .await;
        }
        let worker = ClusterRuntime::test_node(node, false);
        check_ops_alerts(pool, None, &worker, Utc::now)
            .await
            .unwrap();
        assert!(world.quiet());
    }
    let prompt = held_alert_prompt(&mut world).await;
    for (id, node) in [("810000000002", "worker"), ("810000000003", "gateway")] {
        if continuous && id == "810000000003" {
            assert!(!prompt.contains(id), "{prompt}");
            continue;
        }
        let lines: Vec<_> = prompt.lines().filter(|line| line.contains(id)).collect();
        let line = lines[0];
        if id == "810000000002" {
            assert_eq!(lines.len(), 2, "{prompt}");
            assert!(lines[1].contains("AcpSetup"), "{prompt}");
        } else {
            assert_eq!(lines.len(), 1, "{prompt}");
        }
        assert!(
            [node, "4343", "초", "Modal"]
                .iter()
                .all(|s| line.contains(*s)),
            "{line}"
        );
    }
    assert!(!prompt.contains("810000000001") && !prompt.contains("private-queue-content"));
    assert_eq!(public_input(&prompt), "운영 알림");
    world.site.close().await;
}

#[tokio::test]
async fn workspace_ops_alerts_follow_the_parent_without_a_receipt_pg() {
    use crate::server::maintenance::check_ops_alerts;
    use crate::services::chat::queue::retained_notice::provider_exit;
    use crate::services::cluster::intake_router_hook::owner_record;
    use crate::services::cluster::node_registry::ClusterRuntime;

    for provider in ["claude", "codex"] {
        let mut world = ops_world(provider).await;
        let log = crate::config::runtime_root().unwrap();
        let log = log.join("logs/dcserver.stdout.log");
        assert!(log.is_absolute());
        let pool = &world.site.pool.clone();
        let bots = world.bots();
        let registry = crate::services::chat::outbound::registry::new_registry();
        let tick = async |name: &str, ready: bool| {
            let node = ClusterRuntime::test_node(name, ready);
            let target = ready.then_some((&registry, bots.as_ref()));
            check_ops_alerts(pool, target, &node, Utc::now)
                .await
                .unwrap();
        };
        let id = owner_record::OwnerIdentity::new(provider, "4343");
        let mut tx = pool.begin().await.unwrap();
        let owned = owner_record::acquire_owner_in_tx(&mut tx, &id, "remote").await;
        owned.unwrap();
        tx.commit().await.unwrap();
        provider_exit(pool, provider, 4343, "a", INTERRUPTED_MARK)
            .await
            .unwrap();
        world.stalled.send_replace(true);
        let first = tokio::select! {
            turn = world.turn() => turn,
            _ = tick("local", true) => panic!("no outstanding alert"),
        };
        world.stalled.send_replace(false);
        provider_exit(pool, provider, 4344, "b", INTERRUPTED_MARK)
            .await
            .unwrap();
        tokio::join!(tick("local", false), tick("other", true));
        let both = world.turn().await;
        assert_eq!((both.provider.as_str(), both.channel), (provider, 4242));
        assert_ne!(both.origin, first.origin);
        let warning = "앞서 전달됐는지 확인하지 못했습니다";
        assert_eq!(both.prompt.matches(warning).count(), 1);
        for (id, node) in [("<#4343>", "local"), ("<#4344>", "other")] {
            assert_eq!(both.prompt.matches(id).count(), 1);
            let line = both.prompt.lines().find(|line| line.contains(id)).unwrap();
            assert!(line.contains(&format!("{node} · 근거 {} · ", log.display())));
            assert_eq!(line.contains("세션은 remote 서버"), node == "local");
        }
        assert!(both.prompt.find("<#4343>") < both.prompt.find("<#4344>"));
        world.leave(&first).await;
        tick("other", true).await;
        tick("other", true).await;
        assert!(world.quiet());

        world.channels(json!({(provider): "4444"})).await;
        tick("other", true).await;
        let moved = world.turn().await;
        assert_eq!((moved.parent, moved.channel), (4444, 4444));
        assert_ne!(moved.origin, both.origin);
        assert_eq!(moved.prompt, both.prompt);
        world.leave(&moved).await;
        provider_exit(pool, provider, 4345, "c", INTERRUPTED_MARK)
            .await
            .unwrap();
        tick("local", true).await;
        let next = world.turn().await;
        assert!(next.prompt.contains("<#4345>") && !next.prompt.contains(warning));
        assert!(world.quiet());
        world.site.close().await;
    }
}

#[tokio::test]
async fn workspace_ops_alerts_report_quiet_errors_per_channel_pg() {
    use adk_runtime::services::observability::ops_alerts;
    use tracing_subscriber::layer::SubscriberExt;

    let mut world = ops_world("claude").await;
    let start = Utc::now();
    crate::logging::test_capture::pin_callsite_interest();
    for (minutes, channel, expected) in [
        (0, 4343_u64, "새 오류"),
        (0, 4344, "새 오류"),
        (1, 4343, ""),
        (90, 4344, "오류 재발"),
        (120, 4343, "오류 재발"),
        (450, 4344, "오류 재발"),
        (479, 4343, ""),
        (570, 4343, "오류 재발"),
    ] {
        let subscriber = tracing_subscriber::registry().with(ops_alerts::error_layer());
        let _scope = tracing::subscriber::set_default(subscriber);
        if minutes == 0 {
            tracing::error!(
                channel_id = channel,
                channel = 4345_u64,
                "clear write not landed"
            );
        } else if minutes == 90 {
            tracing::error!(channel = ?crate::domain::ids::ChannelId::new(channel), "clear write not landed");
        } else {
            tracing::error!(channel = %channel, "clear write not landed");
        }
        check_waits(&world, start + TimeDelta::minutes(minutes)).await;
        if !expected.is_empty() {
            let turn = world.turn().await;
            assert_eq!(turn.prompt.matches(expected).count(), 1);
            assert!(turn.prompt.contains(&format!("<#{channel}>")));
            world.leave(&turn).await;
        }
        assert!(world.quiet());
    }
    world.site.close().await;
}

#[tokio::test]
async fn workspace_ops_alerts_distinguish_stopped_writers_pg() {
    use crate::services::tui_o::{alarm::AlarmRouter, cutover::test_override, writer::WriterAlarm};
    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::workspace_ops_alerts_distinguish_stopped_writers_pg"
    )) {
        return;
    }
    let mut world = ops_world("codex").await;
    let router = AlarmRouter::for_process(None, None);
    let start = Utc::now();
    check_waits(&world, start).await;
    for (channel, seconds) in [(4343, 1), (4344, 3601)] {
        let now = start + TimeDelta::seconds(seconds);
        let alarm = WriterAlarm::Halted {
            detail: "stopped".into(),
        };
        router.raise_at_for_test(channel, &alarm, std::time::Instant::now());
        check_waits(&world, now).await;
        check_waits(&world, now + TimeDelta::seconds(299)).await;
        assert!(world.quiet());
        check_waits(&world, now + TimeDelta::seconds(300)).await;
        let turn = world.turn().await;
        assert_eq!(turn.prompt.matches("tui_o:halted:").count(), 1);
        assert!(turn.prompt.contains(&format!("tui_o:halted:{channel}")));
        world.leave(&turn).await;
        check_waits(&world, now + TimeDelta::seconds(600)).await;
        assert!(world.quiet());
    }
    world.site.close().await;
}

#[tokio::test]
async fn workspace_ops_alerts_wait_for_the_parent_and_survive_restart_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::server::maintenance::check_ops_alerts;
    use crate::services::chat::queue::retained_notice::provider_exit;
    use crate::services::chat::status::{
        HealthRegistry, end_turn, hold_busy_channel, register_inject_runtime_for_provider,
    };
    use crate::services::cluster::node_registry::ClusterRuntime;

    for kind in [ProviderKind::Claude, ProviderKind::Codex] {
        let provider = kind.as_str();
        let mut world = ops_world(provider).await;
        let bots = world.bots();
        let pool = &world.site.pool.clone();
        let registry = crate::services::chat::outbound::registry::new_registry();
        let runtime = register_inject_runtime_for_provider(
            &registry,
            &[4242],
            Some(pool.clone()),
            kind.clone(),
        )
        .await;
        let node = ClusterRuntime::test_node("local", true);
        let start = Utc::now();
        let clock = |seconds| start + TimeDelta::seconds(seconds);
        let sample = async |registry: &HealthRegistry, seconds| {
            check_ops_alerts(pool, Some((registry, bots.as_ref())), &node, || {
                clock(seconds)
            })
            .await
        };
        runtime.bot_connected.store(true, Ordering::Release);
        sample(&registry, 0).await.unwrap();
        runtime.bot_connected.store(false, Ordering::Release);
        runtime
            .restart
            .reconcile_done
            .store(false, Ordering::Release);
        sample(&registry, 10).await.unwrap();
        sample(&registry, 309).await.unwrap();
        assert!(world.quiet());
        let unavailable =
            check_ops_alerts(pool, Some((&registry, &registry)), &node, || clock(310))
                .await
                .unwrap_err();
        assert!(unavailable.to_string().contains("recipient unavailable"));
        runtime
            .restart
            .reconcile_done
            .store(true, Ordering::Release);
        runtime.bot_connected.store(true, Ordering::Release);
        let tick = async |registry: &HealthRegistry| sample(registry, 311).await;
        world.busy.store(true, Ordering::SeqCst);
        assert!(tick(&registry).await.is_err());
        assert!(world.quiet());
        tick(&registry).await.unwrap();
        let idle = world.turn().await;
        assert_eq!(
            (idle.provider.as_str(), idle.channel, idle.parent),
            (provider, 4242, 4242)
        );
        assert_eq!(idle.prompt.matches("disconnected").count(), 1);
        assert_eq!(idle.prompt.matches("reconcile_in_progress").count(), 1);
        world.leave(&idle).await;
        provider_exit(pool, provider, 4345, "lost", INTERRUPTED_MARK)
            .await
            .unwrap();
        tick(&registry).await.unwrap();
        let lost = world.turn().await;
        tick(&registry).await.unwrap();
        assert!(world.quiet());
        world.finish_turn(&lost, TerminalOutcome::Failed).await;
        tick(&registry).await.unwrap();
        let again = world.turn().await;
        assert_ne!(again.origin, lost.origin);
        assert!(again.prompt.contains("<#4345>"));
        world.leave(&again).await;
        for outcome in [
            TerminalOutcome::Failed,
            TerminalOutcome::Cancelled,
            TerminalOutcome::Empty,
        ] {
            provider_exit(pool, provider, 4345, outcome.as_str(), INTERRUPTED_MARK)
                .await
                .unwrap();
            tick(&registry).await.unwrap();
            let stopped = world.turn().await;
            if outcome == TerminalOutcome::Failed {
                use crate::db::turns::{TurnReceipt, discord_turn_id, record_native_turn_receipt};
                let now = Utc::now();
                let receipt = TurnReceipt {
                    turn_id: &discord_turn_id(stopped.channel, now.timestamp_micros() as u64),
                    channel_id: &stopped.channel.to_string(),
                    agent_id: None,
                    provider,
                    session_key: None,
                    started_at: Some(&(now - TimeDelta::seconds(3)).to_rfc3339()),
                    consumed_origin_ids: std::slice::from_ref(&stopped.origin),
                    outcome,
                    confirmed_at: now,
                };
                record_native_turn_receipt(pool, &receipt, None, None)
                    .await
                    .unwrap();
            } else {
                world.finish_turn(&stopped, outcome).await;
            }
            tick(&registry).await.unwrap();
            assert!(world.quiet(), "{outcome:?} was sent again");
        }
        let busy = hold_busy_channel(&runtime, 4242).await;
        for id in [4343, 4344] {
            provider_exit(pool, provider, id, &id.to_string(), INTERRUPTED_MARK)
                .await
                .unwrap();
            let blocked = tick(&registry).await.unwrap_err();
            assert!(blocked.to_string().contains("recipient unavailable"));
            assert!(world.quiet());
        }
        end_turn(&runtime, 4242).await;
        drop(busy);
        world.busy.store(true, Ordering::SeqCst);
        assert!(tick(&registry).await.is_err());
        assert!(world.quiet());
        let reboot = async || {
            let restarted = crate::services::chat::outbound::registry::new_registry();
            register_inject_runtime_for_provider(
                &restarted,
                &[4242],
                Some(pool.clone()),
                kind.clone(),
            )
            .await;
            tick(&restarted).await.unwrap();
        };
        reboot().await;
        let next = world.turn().await;
        assert_eq!(next.metadata["interrupt_policy"], "next_turn");
        for id in [4343, 4344] {
            assert_eq!(next.prompt.matches(&format!("<#{id}>")).count(), 1);
        }
        reboot().await;
        assert!(world.quiet());
        world.leave(&next).await;
        reboot().await;
        assert!(world.quiet());
        world.site.close().await;
    }
}

#[tokio::test]
async fn workspace_ops_alerts_retry_rejections_without_repeating_notices_pg() {
    use crate::domain::ids::ChannelId;
    use crate::server::maintenance::check_ops_alerts;
    use crate::services::channel_roles::config_projection::remember_channel_name;
    use crate::services::chat::queue::{input_owner, retained_notice};
    use crate::services::cluster::node_registry::ClusterRuntime;
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, QueuePersistenceContext, queued_head::v2_types::StartFailureKind,
    };

    let mut world = World::with(|s| {
        s["workspaces"]["lab"]["ops_alerts"] = json!(true);
        s["workspaces"]["lab"]["decision_agent"] = json!("lab-agent");
    })
    .await;
    let bots = world.bots();
    let pool = &world.site.pool.clone();
    let registry = crate::services::chat::outbound::registry::new_registry();
    let tick = async |at: DateTime<Utc>| {
        check_ops_alerts(
            pool,
            Some((&registry, bots.as_ref())),
            &ClusterRuntime::test_node("local", true),
            || at,
        )
        .await
        .unwrap();
    };
    let channel = ChannelId::new(4242);
    remember_channel_name(channel, "운영");
    remember_channel_name(ChannelId::new(4346), "일감");
    remember_channel_name(ChannelId::new(4347), "대기");
    retained_notice::provider_exit(pool, "claude", channel.get(), "self", INTERRUPTED_MARK)
        .await
        .unwrap();
    retained_notice::pending_unproven(pool, 4347, "person")
        .await
        .unwrap();
    tick(Utc::now()).await;
    let first = world.turn().await;
    assert!(first.prompt.contains("<#4347>") && !first.prompt.contains("<#4242>"));

    let mailboxes = ChannelMailboxRegistry::default();
    let handle = mailboxes.handle(channel);
    let storage =
        QueuePersistenceContext::new(&crate::domain::provider::ProviderKind::Claude, "ops", None);
    handle.v2_ensure_channel(&storage, channel).await.unwrap();
    let source = crate::services::routines::discord_port::RoutineTurnStartRequest::SOURCE;
    let (id, ticket) = input_owner::origin::InputOrigin::stable_identity(
        channel.get(),
        Some(source),
        Some(&first.metadata),
    )
    .unwrap();
    let original = serde_json::from_value(json!({
        "author_id":7,"author_is_bot":true,"channel_id":channel.get(),"message_id":id,
        "source_message_ids":[id],"text":first.prompt,"queued_generation":1
    }))
    .unwrap();
    let context = json!({"origin":"headless","source":source,"metadata":first.metadata});
    handle
        .v2_admit_ticket_with_context(original, ticket, context)
        .await
        .unwrap();
    for _ in 0..2 {
        let _ = handle
            .v2_request(|slot| {
                let owner = slot.as_mut().ok_or("missing owner")?;
                let front = owner.front().ok_or("missing front")?;
                owner.grant_front(&front)?;
                owner
                    .claim_turn(front.1.message_id, &front)
                    .ok_or("unclaimed")?;
                owner.start_failed(
                    &front,
                    owner.claim_number(),
                    std::slice::from_ref(&front.1),
                    StartFailureKind::Opaque,
                    "offline",
                )
            })
            .await
            .unwrap();
    }
    let notices =
        input_owner::notice::drain_synchronously_for_tests(pool, &handle, "claude", channel.get())
            .await
            .unwrap();
    assert_eq!(notices, 0);
    let at = Utc::now();
    tick(at).await;
    let retry = world.turn().await;
    assert_ne!(retry.origin, first.origin);
    assert_eq!(retry.prompt, first.prompt);
    let denied = at + TimeDelta::minutes(1);
    finish_turn(pool, &retry, TerminalOutcome::Failed, "lab-agent", denied)
        .await
        .unwrap();
    tick(denied).await;
    tick(denied + TimeDelta::seconds(599)).await;
    assert!(world.quiet());
    tick(denied + TimeDelta::minutes(10)).await;
    let delayed = world.turn().await;
    assert_ne!(delayed.origin, retry.origin);
    assert_eq!(delayed.prompt, first.prompt);
    let next = denied + TimeDelta::minutes(11);
    finish_turn(pool, &delayed, TerminalOutcome::Failed, "lab-agent", next)
        .await
        .unwrap();
    tick(next).await;
    assert!(world.quiet());
    retained_notice::provider_exit(pool, "claude", 4346, "new", INTERRUPTED_MARK)
        .await
        .unwrap();
    tick(next + TimeDelta::minutes(1)).await;
    let done = world.turn().await;
    assert_ne!(done.origin, delayed.origin);
    assert!(done.prompt.contains("<#4346>") && done.prompt.contains("<#4347>"));
    world.leave(&done).await;
    tick(next + TimeDelta::minutes(11)).await;
    assert!(world.quiet());
    world.site.close().await;
}

async fn review_reply(world: &World, turn: &Turn, choice: &str) -> Value {
    let path = format!("{}/result", turn.run());
    let token = turn.told("run submit").split_whitespace().nth(8).unwrap();
    let mut body = json!({"token":"unrelated","report":{"hold_choice":choice,"reason":"필요한 자료를 확인했습니다."}});
    world
        .site
        .send("POST", &path, body.clone())
        .await
        .refused(409, "token_mismatch");
    body["token"] = json!(token);
    world.site.done("POST", &path, body).await
}

#[tokio::test]
async fn idle_guard_deadline_requires_owner_and_releases_early_pg() {
    let mut world = manual_limits().await;
    world.shaped("code", headless(), observes).await;
    let path = "/projects/code/items";
    world.add("code", "publish", "초안").await;
    world.add("code", "next", "초안").await;
    let publish = world.site.get(&format!("{path}/publish")).await;
    let item = world.site.get(&format!("{path}/next")).await;
    let at = Utc::now() + TimeDelta::days(1);
    let waiting = format!("{path}/next/waiting");
    let proposal = |text: &str, condition: Value| {
        json!({"expected_item_revision":item["item"]["revision"],
        "waiting":{"reason":"blocked","text":text,"condition":condition}})
    };
    let clock = json!({"kind":"after","at":at,"automatic":"scheduled"});
    let mut release = json!({"kind":"item_released","uid":publish["item"]["uid"]});
    let missing = world
        .site
        .send("PUT", &waiting, proposal("사용자 승인 대기", clock.clone()))
        .await;
    let vague = world
        .site
        .send("PUT", &waiting, proposal("내일 재개", clock.clone()))
        .await;
    missing.refused(422, "waiting_decision_required");
    vague.refused(422, "schedule_reason_required");
    world
        .site
        .send("PUT", &waiting, proposal("자료 대기", release.clone()))
        .await
        .refused(422, "dependency_result_required");
    release["required_result"] = json!("시험판 URL");
    let mut approved = clock;
    approved["why"] = json!("시험판이 없으면 내일 정규 공개 때만 확인할 수 있음");
    approved["earlier"] = release;
    let proposed = world
        .site
        .done("PUT", &waiting, proposal("공개 대기", approved))
        .await;
    assert_eq!(proposed["item"]["waiting"]["condition"]["pending"], true);
    let engine = tick_engine(&world, Some(world.bots()));
    engine.tick(&world.site.config).await.unwrap();
    let owner = world.turn().await;
    review_reply(&world, &owner, "wait").await;
    let held = world.site.get(&format!("{path}/next")).await;
    let card = &held["item"]["waiting"];
    assert_eq!(
        card["condition"]["at"]
            .as_str()
            .unwrap()
            .parse::<DateTime<Utc>>()
            .unwrap(),
        at
    );
    assert!(card["text"].as_str().unwrap().contains("정규 공개"));
    assert!(card["condition"]["pending"].is_null());
    let server = world.serve(SOON);
    let done = world.status("code", "next", "done").await;
    assert!(done["waiting"].is_null());
    world.called("write-next", 1).await;
    world.close(server).await;
}

async fn item_action(world: &World, id: &str, action: &str) {
    let path = format!("/projects/code/items/{id}/actions");
    let body = json!({"action":action,"reason":"앞 일감 상태 변경"});
    world.site.done("POST", &path, body).await;
}

#[tokio::test]
async fn predecessor_order_survives_until_that_predecessor_fails_pg() {
    let mut world = manual_limits().await;
    world.shaped("code", headless(), observes).await;
    let items = "/projects/code/items";
    for id in ["remote", "other", "channel"] {
        let body = json!({
            "id": id, "title": format!("{id} 확인"),
            "acceptance": [{"id": "done", "text": "된다"}]
        });
        world.site.done("POST", items, body).await;
    }
    let mut work = json!({"id":"make","title":"초안","priority":"1","acceptance":[{"id":"one","text":"구현"}],"depends_on":["other","remote"]});
    world
        .site
        .send("POST", items, work.clone())
        .await
        .refused(422, "dependency_result_required");
    work["required_results"] = json!({"remote":"원격 확인 보고서","other":"다른 확인 보고서"});
    world.site.done("POST", items, work).await;
    let hold = async |world: &World, id: &str, condition: Value| {
        let path = format!("{items}/{id}");
        let rev = world.site.get(&path).await["item"]["revision"].take();
        let body = json!({"expected_item_revision":rev,
            "waiting":{"reason":"blocked","text":"시험 채널 차례","condition":condition}});
        let path = format!("{path}/waiting");
        world.site.done("PUT", &path, body).await;
    };
    let after = async |world: &World, id: &str| {
        let item = world.site.get(&format!("{items}/{id}")).await;
        json!({"kind":"item_released","uid":item["item"]["uid"],"required_result":"시험 결과"})
    };
    let orders = async |world: &World| {
        let mut lines = item_lines(world).await;
        lines.retain(|line| line.contains("담당이 순서에서 뺀 앞 일감"));
        lines
    };
    let check = format!("{items}/check");
    for (id, title) in [("check", "시험 채널 확인"), ("hand", "손으로 확인")] {
        world.add("code", id, title).await;
        let channel = after(&world, "channel").await;
        hold(&world, id, channel).await;
    }
    for _ in 0..3 {
        idle_tick(&world).await;
    }
    assert!(world.quiet());
    let make = world.site.get(&format!("{items}/make")).await["item"].take();
    let held = world.site.get(&check).await["item"].take();
    assert_eq!(make["depends_on"], json!(["other", "remote"]));
    assert_eq!(held["waiting"]["condition"]["kind"], "item_released");
    assert!(world.runs(&make).await.is_empty() && world.runs(&held).await.is_empty());

    item_action(&world, "remote", "cancel").await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    let first = world.turn().await;
    assert!(first.prompt.contains("원격 확인 보고서"));
    assert!(!first.prompt.contains("다른 확인 보고서"));
    idle_tick(&world).await;
    assert!(world.quiet());
    review_reply(&world, &first, "go").await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    assert!(world.quiet());
    let waiting = world.site.get(&format!("{items}/make")).await["item"].take();
    assert_eq!(waiting["depends_on"], json!(["other"]));
    assert_eq!(waiting["status"], "waiting");
    let worked = async |world: &World| {
        let runs = world.runs(&make).await;
        runs.iter().any(|run| run["kind"] == "work")
    };
    assert!(!worked(&world).await);
    let mut told = orders(&world).await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(" · 초안 · ") && told[0].contains("‘remote 확인’(취소)"));
    assert!(told[0].contains("남은 앞 일감을 기다려요"));
    assert!(!told[0].contains("시작") && !told[0].contains("other"));
    item_action(&world, "other", "cancel").await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    let next = world.turn().await;
    assert!(next.prompt.contains("다른 확인 보고서"));
    item_action(&world, "other", "reopen").await;
    let finish = crate::domain::pipeline::Action::Finish {
        reason: "이슈가 닫힘".into(),
    };
    projects::control::act(
        &world.site.pool,
        &world.site.config.workspaces,
        ("code", "other"),
        &finish,
        "tester",
    )
    .await
    .unwrap();
    idle_tick(&world).await;
    assert!(worked(&world).await);
    assert_eq!(orders(&world).await, told);

    item_action(&world, "channel", "cancel").await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    for _ in 0..2 {
        let asked = world.turn().await;
        assert!(asked.prompt.contains("시험 결과"));
        world.leave(&asked).await;
    }
    idle_tick(&world).await;
    idle_tick(&world).await;
    assert!(world.quiet());
    let asked = world.site.get(&check).await["item"].take();
    assert!(asked["waiting"]["decision_request_id"].is_string());
    sqlx::query("UPDATE decision_requests SET created_at = created_at - INTERVAL '2 minutes'")
        .execute(&world.site.pool)
        .await
        .unwrap();
    let lines = item_lines(&world).await;
    let person = lines.iter().filter(|line| line.contains("답해 주세요"));
    assert_eq!(person.count(), 2, "{lines:?}");
    assert_eq!(orders(&world).await, told);
    let last = json!({"id":"last","title":"마지막 확인","priority":"1","depends_on":["check"],
        "acceptance":[{"id":"one","text":"확인"}],"required_results":{"check":"시험 결과"}});
    world.site.done("POST", items, last).await;
    for (id, title) in [("next", "다음 확인"), ("timed", "시각 확인")] {
        world.add("code", id, title).await;
    }
    let failing = after(&world, "check").await;
    hold(&world, "next", failing).await;
    let clock = json!({"kind":"after","at":Utc::now() + TimeDelta::days(1),
        "automatic":"scheduled","why":"내일 정규 공개 때만 확인할 수 있음"});
    hold(&world, "timed", clock).await;
    for (id, choice) in [("check", "stop"), ("hand", "go")] {
        let item = world.site.get(&format!("{items}/{id}")).await["item"].take();
        let question = world.runs(&item).await.pop().unwrap();
        world.decide(&question, Some(choice)).await;
    }
    idle_tick(&world).await;
    world.status("code", "check", "failed").await;
    let hand = world.site.get(&format!("{items}/hand")).await["item"].take();
    assert!(hand["waiting"]["condition"].is_null());
    idle_tick(&world).await;
    idle_tick(&world).await;
    for _ in 0..3 {
        let asked = world.turn().await;
        let timed = asked.prompt.contains("정규 공개");
        review_reply(&world, &asked, ["go", "wait"][usize::from(timed)]).await;
    }
    let lines = orders(&world).await;
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0], told[0]);
    for title in ["마지막 확인", "다음 확인"] {
        let by = format!(" · {title} · ");
        let line = lines.iter().find(|line| line.contains(&by)).unwrap();
        assert!(line.contains("‘시험 채널 확인’(실패)") && line.contains("시작해요"));
    }
    let scan = json!({
        "id": "scan", "title": "자료 확인", "acceptance": [{"id": "done", "text": "된다"}]
    });
    world.site.done("POST", items, scan).await;
    world.add("code", "publish", "발행").await;
    hold(&world, "publish", after(&world, "scan").await).await;
    item_action(&world, "scan", "cancel").await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    let asked = world.turn().await;
    assert!(asked.prompt.contains("자료 확인"));
    review_reply(&world, &asked, "go").await;
    told = orders(&world).await;
    assert_eq!(told.len(), 4, "{told:?}");
    assert_eq!(told[..3], lines);
    assert!(told[3].contains(" · 발행 · ") && told[3].contains("‘자료 확인’(취소)"));
    assert!(told[3].contains("시작해요"));
    for line in &told {
        assert_eq!(line.lines().count(), 1, "{line}");
        assert!(line.contains("담당이 순서에서 뺀 앞 일감"), "{line}");
    }
    assert_eq!(orders(&world).await, told);
    assert!(world.quiet());

    sqlx::raw_sql(
        "DELETE FROM message_outbox WHERE reason_code = 'project_item';
         UPDATE project_events SET payload = payload - 'blocked'",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    assert!(orders(&world).await.is_empty());
    world.site.close().await;
}

async fn idle_tick(world: &World) {
    tick_engine(world, Some(world.bots()))
        .tick(&world.site.config)
        .await
        .unwrap();
}

async fn restart_project(world: &World) {
    let stop = json!({"mode":"finish","reason":"점검"});
    world.site.done("POST", "/projects/code/stop", stop).await;
    world
        .until("/projects/code", "project", |p| p["control"] == "stopped")
        .await;
    world
        .site
        .done("POST", "/projects/code/resume", json!({"reason":"계속"}))
        .await;
    idle_tick(world).await;
    idle_tick(world).await;
}

#[tokio::test]
async fn idle_guard_pending_deadline_survives_stop_and_resume_pg() {
    let mut world = manual_limits().await;
    world.shaped("code", headless(), observes).await;
    world.add("code", "next", "초안").await;
    let path = "/projects/code/items/next";
    let item = world.site.get(path).await["item"].take();
    let at = Utc::now() + TimeDelta::days(1);
    let body = json!({"expected_item_revision":item["revision"],"waiting":{"reason":"blocked","text":"공개 대기",
        "condition":{"kind":"after","at":at,"automatic":"scheduled","why":"내일 정규 공개 때만 확인할 수 있음"}}});
    world
        .site
        .done("PUT", &format!("{path}/waiting"), body)
        .await;
    idle_tick(&world).await;
    let first = world.turn().await;
    restart_project(&world).await;
    assert!(world.runs(&item).await.iter().all(|r| r["kind"] != "work"));
    let again = world.turn().await;
    assert_ne!(first.origin, again.origin);
    assert!(world.quiet());
    world.leave(&again).await;
    idle_tick(&world).await;
    let run = world.site.get(&again.run()).await["run"].take();
    let request = world.request(&run).await;
    assert!(request.context.contains("정규 공개") && !request.context.contains("since"));
    world.decide(&run, Some("stop")).await;
    idle_tick(&world).await;
    let stopped = world.site.get(path).await["item"].take();
    assert_eq!(stopped["status"], "failed");
    assert_eq!(stopped["status_reason"]["stopped"], "중단");
    world
        .site
        .done(
            "POST",
            &format!("{path}/actions"),
            json!({"action":"reopen","reason":"다시 확인"}),
        )
        .await;
    let reopened = world.site.get(path).await["item"].take();
    assert!(reopened["status_reason"]["stopped"].is_null());
    idle_tick(&world).await;
    idle_tick(&world).await;
    let reopened = world.turn().await;
    world.leave(&reopened).await;
    idle_tick(&world).await;
    let ask = world.site.get(&reopened.run()).await;
    world.decide(&ask["run"], Some("wait")).await;
    idle_tick(&world).await;
    let approved = world.site.get(path).await["item"].take();
    let held = &approved["waiting"];
    assert_eq!(held["condition"]["at"], json!(at));
    assert!(held["condition"]["pending"].is_null());
    assert!(world.quiet());
    let waiting = format!("{path}/waiting");
    let changed = json!({"expected_item_revision":approved["revision"],
        "waiting":{"reason":"blocked","text":"한도 대기","condition":{"kind":"after",
        "at":Utc::now()-TimeDelta::minutes(1),"automatic":"quota","why":"지정된 시각에 한도 초기화"}}});
    let proposed = world.site.done("PUT", &waiting, changed).await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    assert!(world.runs(&item).await.iter().all(|r| r["kind"] != "work"));
    let clear = json!({"expected_item_revision":proposed["item"]["revision"],"waiting":null});
    world.site.done("PUT", &waiting, clear).await;
    idle_tick(&world).await;
    assert!(world.runs(&item).await.iter().any(|r| r["kind"] == "work"));
    world.site.close().await;
}

#[tokio::test]
async fn stale_dependency_answer_keeps_the_current_order_pg() {
    let mut world = manual_limits().await;
    world.shaped("code", headless(), observes).await;
    let items = "/projects/code/items";
    world
        .site
        .done(
            "POST",
            items,
            json!({
                "id":"remote","title":"다른 컴퓨터에서 확인",
                "acceptance":[{"id":"done","text":"된다"}]
            }),
        )
        .await;
    world
        .site
        .done(
            "POST",
            items,
            json!({"id":"other","title":"새 순서","acceptance":[{"id":"done","text":"된다"}]}),
        )
        .await;
    world
        .site
        .done(
            "POST",
            items,
            json!({"id":"make","title":"초안","priority":"1",
        "acceptance":[{"id":"one","text":"구현"}],"depends_on":["remote"],
        "required_results":{"remote":"원격 확인 보고서"}}),
        )
        .await;
    item_action(&world, "remote", "cancel").await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    let unanswered = world.turn().await;
    restart_project(&world).await;
    let again = world.turn().await;
    assert_ne!(again.origin, unanswered.origin);
    assert!(again.prompt.contains("원격 확인 보고서"));
    idle_tick(&world).await;
    assert!(world.quiet());
    item_action(&world, "remote", "reopen").await;
    let late = review_reply(&world, &again, "go").await;
    assert_eq!(late["accepted"], false);
    let run = world.site.get(&again.run()).await;
    assert_eq!(run["run"]["outcome"], "superseded");
    idle_tick(&world).await;
    idle_tick(&world).await;
    assert!(world.quiet());
    let path = format!("{items}/make");
    let item = world.site.get(&path).await["item"].take();
    assert_eq!(item["depends_on"], json!(["remote"]));
    item_action(&world, "remote", "cancel").await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    let replaced = world.turn().await;
    let revision = world.site.get(&path).await["item"]["revision"].take();
    let rewire = json!({"expected_revision":revision,"depends_on":["other"],"required_results":{"other":"새 결과"}});
    world.site.done("PATCH", &path, rewire).await;
    idle_tick(&world).await;
    idle_tick(&world).await;
    assert!(world.quiet());
    let run = world.site.get(&replaced.run()).await;
    assert_eq!(run["run"]["outcome"], "superseded");
    let item = world.site.get(&path).await["item"].take();
    assert_eq!(item["depends_on"], json!(["other"]));
    world.site.close().await;
}

async fn long_ended(world: &World) {
    sqlx::query(
        "UPDATE turns SET terminal_confirmed_at = terminal_confirmed_at - INTERVAL '11 minutes'",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn an_item_that_cannot_start_is_told_once_per_wait_pg() {
    use crate::domain::pipeline::WaitReason;
    let age = async |world: &World, reason: &str, minutes: i64| {
        let item = world.waits("code", "old", reason).await;
        let index = item["status_reason"]["waiting"]
            .as_array()
            .unwrap()
            .iter()
            .position(|entry| entry["reason"] == reason)
            .unwrap();
        sqlx::query(
            "UPDATE project_items SET status_reason = jsonb_set(status_reason,
                ARRAY['waiting', $2, 'since'], to_jsonb($3::bigint)) WHERE uid = $1",
        )
        .bind(item["uid"].as_str().unwrap().parse::<Uuid>().unwrap())
        .bind(index.to_string())
        .bind((Utc::now() - TimeDelta::minutes(minutes)).timestamp_micros())
        .execute(&world.site.pool)
        .await
        .unwrap();
    };

    for (reason, label, wake) in [
        ("repo_unmapped", WaitReason::RepoUnmapped.label(), false),
        ("repo_unmapped", WaitReason::RepoUnmapped.label(), true),
        ("no_node", WaitReason::NoNode.label(), true),
        ("resource", WaitReason::Resource.label(), true),
    ] {
        let mut world = World::with(|source| {
            source["projects"]["max_agent_runs"] = json!(4);
            source["cluster"]["api_base_url"] = json!("https://desk.example.com");
            if reason == "no_node" {
                source["workspaces"]["lab"]["nodes"] = json!(["unavailable"]);
            }
        })
        .await;
        let _fallback = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_REPO_DIR",
            &world.tools.path().join("absent"),
        );
        let mut body = draft("code", thread());
        body["project"]["max_active_items"] = json!(4);
        body["project"]["wake_owner"] = json!(wake);
        body["project"]["umbrella_issue"] = Value::Null;
        if reason == "repo_unmapped" {
            world::commits(&mut body);
            body["project"]["status"] = json!("planned");
        }
        if reason == "resource" {
            body["pipeline"]["stages"][0]["resource"] = json!("write");
        }
        let created = world.site.done("POST", "/projects", body).await;
        if reason == "repo_unmapped" {
            let start =
                json!({"expected_revision":created["project"]["revision"],"status":"active"});
            world.site.done("PATCH", "/projects/code", start).await;
        }

        if reason == "resource" {
            world.add("code", "holder", "자원 사용").await;
            assert!(item_lines(&world).await.is_empty());
            let holder = world.turn().await;
            let started = |run: &Value| run["state"] == "started";
            let run = world.until(&holder.run(), "run", started).await;
            assert_eq!(run["resource_held"], true);
        }
        world.add("code", "old", "대기 중인 일감").await;
        assert!(item_lines(&world).await.is_empty());
        assert!(world.quiet());

        let waits = reason != "resource";
        let expected = usize::from(waits && !wake);
        let rounds = if reason == "repo_unmapped" { 2 } else { 1 };
        for episode in 1..=rounds {
            age(&world, reason, 14).await;
            assert_eq!(
                item_lines(&world).await.len(),
                (episode - 1) * (expected + 1)
            );
            assert!(world.quiet());

            age(&world, reason, 16).await;
            let lines = item_lines(&world).await;
            let mut waits_only = lines
                .iter()
                .filter(|line| !line.contains("하지 않기로 했어요"));
            assert_eq!(
                waits_only.clone().count(),
                episode * expected,
                "{reason}: {lines:?}"
            );
            assert!(waits_only.all(|line| {
                line.contains("구현")
                    && line.contains("15분")
                    && line.contains(label)
                    && !line.contains("github.repo_dirs")
            }));
            let links: Vec<Value> = sqlx::query_scalar(
                "SELECT session_notice->'links' FROM message_outbox WHERE reason_code = 'project_item'",
            )
            .fetch_all(&world.site.pool)
            .await
            .unwrap();
            let page = "https://desk.example.com/projects?id=code&item=old";
            assert!(
                links.iter().all(|by| *by == json!([["일감 보기", page]])),
                "{links:?}"
            );
            if wake && waits {
                let turn = world.turn().await;
                assert_eq!((turn.channel, turn.parent), (4242, 4242));
                assert!(turn.origin.starts_with("project-wake:"));
                assert!(turn.prompt.contains(label));
                world.leave(&turn).await;
                if episode == rounds {
                    assert_eq!(item_lines(&world).await, lines);
                    long_ended(&world).await;
                    let blocked = item_lines(&world).await;
                    assert_eq!(blocked.len(), lines.len() + 1, "{blocked:?}");
                    let last = blocked.last().unwrap();
                    assert!(last.contains("풀어 주세요") && last.contains(label));
                    assert_eq!(item_lines(&world).await, blocked);
                    assert!(world.quiet());
                    break;
                }
            }
            assert!(world.quiet());
            assert_eq!(item_lines(&world).await, lines);
            assert!(world.quiet());

            if episode < rounds {
                item_action(&world, "old", "cancel").await;
                let cancelled = item_lines(&world).await;
                assert_eq!(cancelled.len(), lines.len() + 1);
                assert!(cancelled.last().unwrap().contains("하지 않기로 했어요"));
                let stopped = world.status("code", "old", "cancelled").await;
                assert!(stopped["status_reason"]["waiting"].is_null());
                item_action(&world, "old", "reopen").await;
                assert_eq!(item_lines(&world).await, cancelled);
                world.waits("code", "old", reason).await;
                assert!(world.quiet());
            }
        }
        world.site.close().await;
    }
}

#[tokio::test]
async fn a_silent_item_is_told_once_per_stall_and_wakes_only_an_owner_who_asked_pg() {
    use crate::db::dispatched_sessions::session_moved_pg;
    use crate::db::projects::notices;
    const QUIET: &str = "UPDATE stage_runs SET started_at = started_at - INTERVAL '1 hour',
        evidence = jsonb_set(evidence, '{called_at}', to_jsonb(NOW() - INTERVAL '11 minutes')) WHERE id = $1";
    for wake in [false, true] {
        let mut world = World::open().await;
        let server = world.serve(SOON);
        let asks = |body: &mut Value| body["project"]["wake_owner"] = json!(wake);
        world.shaped("code", thread(), asks).await;
        world.add("code", "old", "초안").await;
        let first = world.turn().await;
        let run = world
            .until(&first.run(), "run", |r| r["state"] == "started")
            .await;
        drop(server);
        assert!(item_lines(&world).await.is_empty() && world.quiet());

        let report =
            |reason: &str| json!({"status": "pending", "reason": reason, "check_after_s": 600});
        world.report(&first, report("빌드 중")).await;
        let item = world.site.get("/projects/code/items/old").await["item"].take();
        let status = world.site.get("/projects/code/status").await;
        let listed = &status["items"][0]["progress"];
        assert_eq!(listed["reason"], item["progress"]["reason"]);
        assert_eq!(item["progress"]["reason"], "빌드 중");
        for field in ["started_at", "last_moved_at", "next_check_at"] {
            assert_eq!(at(&listed[field]), at(&item["progress"][field]));
        }
        let shown = crate::cli::project::format_status(&status).unwrap();
        assert!(shown.contains("진행 중 이유 빌드 중"), "{shown}");

        world.sql(QUIET, &run).await;
        let stalled = async || {
            let mut conn = world.site.pool.acquire().await.unwrap();
            let found = notices::pending(&mut conn, "code", 10).await.unwrap();
            found.iter().any(|notice| notice.what == "stalled")
        };
        assert!(!stalled().await, "the next check is still ahead");
        let asks_person = "UPDATE stage_runs SET check_after = NULL,
            verdict = jsonb_set(verdict, '{report,reason}', '\"사용자 답변을 기다려요\"') WHERE id = $1";
        world.sql(asks_person, &run).await;
        assert!(!stalled().await, "a person has to answer");
        world.report(&first, report("빌드 중")).await;
        world
            .sql(
                "UPDATE stage_runs SET check_after = NULL, evidence = evidence || jsonb_build_object(
                     'waiting_resource', 'write', 'waiting_until', NOW() + INTERVAL '1 minute') WHERE id = $1",
                &run,
            )
            .await;
        assert!(!stalled().await, "the resource is taken");
        world
            .sql(
                "UPDATE stage_runs SET evidence = evidence - 'waiting_resource' - 'waiting_until' WHERE id = $1",
                &run,
            )
            .await;

        let channel = first.channel.to_string();
        sqlx::query(
            "INSERT INTO sessions (session_key, agent_id, provider, status, channel_id, last_heartbeat)
             VALUES ('lab:old', 'lab-agent', 'claude', 'turn_active', $1, NOW())",
        )
        .bind(&channel)
        .execute(&world.site.pool)
        .await
        .unwrap();
        let pool = world.site.pool.clone();
        let moved = async |ago: i64| {
            let at = Utc::now() - chrono::Duration::seconds(ago);
            session_moved_pg(&pool, &channel, at).await.unwrap();
        };
        for round in 1..=2 {
            let lines = item_lines(&world).await;
            assert_eq!(lines.len(), if wake { 0 } else { round }, "{lines:?}");
            assert!(
                lines
                    .iter()
                    .all(|line| line.contains("10분 넘게 멈춰 있어요"))
            );
            if wake {
                let turn = world.turn().await;
                assert_eq!((turn.channel, turn.parent), (4242, 4242));
                assert!(turn.origin.starts_with("project-wake:"));
                world.leave(&turn).await;
                if round == 2 {
                    assert!(item_lines(&world).await.is_empty());
                    long_ended(&world).await;
                    let blocked = item_lines(&world).await;
                    assert_eq!(blocked.len(), 1, "{blocked:?}");
                    assert!(blocked[0].contains("풀어 주세요"), "{blocked:?}");
                    assert_eq!(item_lines(&world).await, blocked);
                    assert!(world.quiet());
                    break;
                }
            }
            assert_eq!(item_lines(&world).await, lines);
            assert!(world.quiet());
            moved(620).await;
            assert_eq!(item_lines(&world).await, lines, "a late reading");
            assert!(world.quiet());
            moved(0).await;
            assert_eq!(item_lines(&world).await, lines);
            let called = "UPDATE stage_runs SET evidence = jsonb_set(evidence, '{called_at}',
                to_jsonb((evidence->>'called_at')::timestamptz - INTERVAL '15 minutes')) WHERE id = $1";
            world.sql(called, &run).await;
            for aged in [
                "UPDATE sessions SET last_progress_at = last_progress_at - INTERVAL '15 minutes'",
                "UPDATE message_outbox SET created_at = created_at - INTERVAL '15 minutes'",
                "UPDATE project_events SET created_at = created_at - INTERVAL '15 minutes'
                 WHERE kind = 'owner_woken'",
            ] {
                sqlx::query(aged).execute(&world.site.pool).await.unwrap();
            }
        }
        world.site.close().await;
    }
}

#[tokio::test]
async fn an_item_out_of_retries_is_told_once_and_wakes_only_an_owner_who_asked_pg() {
    for wake in [false, true] {
        let mut world = World::open().await;
        let server = world.serve(FALLBACK);
        world
            .shaped("code", thread(), |body| {
                strict(body);
                body["pipeline"]["stages"][0]["limit"] = json!(2);
                body["project"]["wake_owner"] = json!(wake);
            })
            .await;
        world.add("code", "fine", "초안").await;
        let fine = world.turn().await;
        world.write(&fine).await;
        assert_eq!(world.steps("code", "fine").await, PASSED);
        assert!(item_lines(&world).await.is_empty() && world.quiet());
        let refused = json!({"status":"ok","measures":{"score":0},
            "failures":[{"class":"default","reasons":["제목이 빠졌습니다"]}]});
        world.answers("check-stuck", &refused);
        world.add("code", "stuck", "제목").await;
        for _ in 0..2 {
            let turn = world.turn().await;
            world.write(&turn).await;
        }
        let question = world.question("code", "stuck").await;
        drop(server);
        sqlx::query("UPDATE decision_requests SET created_at = created_at - INTERVAL '2 minutes'")
            .execute(&world.site.pool)
            .await
            .unwrap();
        let lines = item_lines(&world).await;
        let told = |words: &str| lines.iter().filter(|line| line.contains(words)).count();
        let words = ["다시 하고 있어요", "실패해 멈췄어요", "답해 주세요"];
        let gave_up = usize::from(!wake);
        assert_eq!(words.map(told), [0, gave_up, 1], "{lines:?}");
        assert_eq!(lines.len(), 1 + gave_up, "{lines:?}");
        let woken = if wake { Some(world.turn().await) } else { None };
        world.decide(&question, Some("stop")).await;
        let stopped = item_lines(&world).await;
        assert_eq!(stopped.len(), lines.len() + 1, "{stopped:?}");
        assert!(stopped.last().unwrap().contains("하지 않기로 했어요"));
        world.status("code", "stuck", "failed").await;
        assert!(world.quiet());
        if let Some(turn) = woken {
            assert_eq!((turn.channel, turn.parent), (4242, 4242));
            assert!(turn.prompt.contains("채널에 글을 쓰지 마세요"));
            sqlx::query(
                "UPDATE stage_runs SET verdict = verdict - 'choice' WHERE outcome = 'stopped'",
            )
            .execute(&world.site.pool)
            .await
            .unwrap();
            world.leave(&turn).await;
            assert_eq!(item_lines(&world).await, stopped);
            long_ended(&world).await;
            let blocked = item_lines(&world).await;
            assert_eq!(blocked.len(), stopped.len() + 1, "{blocked:?}");
            assert!(
                blocked.last().unwrap().contains("풀어 주세요"),
                "{blocked:?}"
            );
            assert_eq!(item_lines(&world).await, blocked);
            assert!(world.quiet(), "the failure and the stop share one wake");
        }
        world.site.close().await;
    }
    for errored in [false, true] {
        failed_tool_is_told_once_and_redo_runs_only_that_stage(errored).await;
    }
    for (wake, limit) in [(false, 4), (true, 4), (true, 2)] {
        returned_work_is_told_at_its_third_start(wake, limit).await;
    }
}

#[tokio::test]
async fn a_tool_stop_told_before_an_update_is_not_told_again_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world
        .shaped("code", headless(), |body| {
            body["pipeline"]["stages"][2]["limit"] = json!(2);
        })
        .await;
    world.answers(
        "land-stuck",
        &json!({"status":"failed","reason":"disk is full"}),
    );
    world.add("code", "stuck", "초안").await;
    world.turn().await;
    drop(server);
    sqlx::query("DELETE FROM message_outbox")
        .execute(&world.site.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO message_outbox (target, content, bot, source, reason_code, dedupe_key, status)
         SELECT 'channel:4242', 'told', 'notify', 'system', 'project_item',
             'project:code:failed:' || id, 'sent'
         FROM stage_runs WHERE stage_id = 'land' AND kind = 'work' AND outcome = 'failed'",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    for _ in 0..3 {
        tick_engine(&world, Some(world.bots()))
            .tick(&world.site.config)
            .await
            .unwrap();
    }
    let told: Vec<String> = sqlx::query_scalar("SELECT content FROM message_outbox")
        .fetch_all(&world.site.pool)
        .await
        .unwrap();
    assert_eq!(told, ["told", "told"]);
    world.site.close().await;
}

#[tokio::test]
async fn a_review_failure_stays_off_the_channel_while_the_owner_checks_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world
        .shaped("code", headless(), |body| {
            let stages = &mut body["pipeline"]["stages"];
            stages[2]["limit"] = json!(2);
            stages[2]["outputs"]["main_commit"] = json!("commit");
            stages[3] = json!({"id":"verify","name":"검증","judges":"land","needs":["make"],
                "criteria":"acceptance","on_fail":"land",
                "run":{"agent":"writer","brief":"확인한다"}});
        })
        .await;
    let repo = world.repository();
    let lands = |world: &World, digit: &str| {
        let landed = json!({"status":"ok","outputs":{
            "main":{"text":"초안"},"main_commit":digit.repeat(40)}});
        world.answers("land-stuck", &landed);
    };
    lands(&world, "a");
    world.add("code", "stuck", "초안").await;
    for _ in 0..2 {
        let turn = world.turn().await;
        lands(&world, "b");
        world.report(&turn, marks(false)).await;
    }
    let review = world.turn().await;
    assert!(review.origin.starts_with("project-limit:"));
    assert_ne!(review.parent, review.channel);
    assert!(review.prompt.contains("빠졌습니다"), "{}", review.prompt);
    drop(server);
    sqlx::query(
        "UPDATE stage_runs SET reserved_at = reserved_at - INTERVAL '2 minutes',
             started_at = started_at - INTERVAL '2 minutes',
             settled_at = settled_at - INTERVAL '2 minutes' WHERE kind = 'work'",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    let lines = item_lines(&world).await;
    assert!(
        lines.is_empty(),
        "담당 확인 중에 채널에 알렸어요. {lines:?}"
    );
    drop(repo);
    world.site.close().await;
}

async fn failed_tool_is_told_once_and_redo_runs_only_that_stage(errored: bool) {
    let mut world = manual_limits().await;
    let mut server = world.serve(SOON);
    world
        .shaped("code", headless(), |body| {
            body["pipeline"]["stages"][2]["limit"] = json!(2);
        })
        .await;
    let why = "disk is full";
    let file = if errored {
        "land-stuck.broken"
    } else {
        "land-stuck.answer"
    };
    if errored {
        world.file(file, why);
    } else {
        world.answers("land-stuck", &json!({"status":"failed","reason":why}));
    }
    let asked = async |world: &World| {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM decision_requests")
            .fetch_one(&world.site.pool)
            .await
            .unwrap()
    };
    world.add("code", "stuck", "초안").await;
    let calls = if errored { 4 } else { 2 };
    for round in 1..=2 {
        if errored {
            for attempt in 1..=3 {
                let seen = world
                    .called("land-stuck", calls * (round - 1) + attempt)
                    .await;
                let id = seen.last().unwrap()["runs"][0]["run_id"].as_str().unwrap();
                let run = world
                    .until(&format!("/project-runs/{id}"), "run", |r| {
                        r["outcome"] == "errored"
                    })
                    .await;
                assert_eq!(run["stage_id"], "land");
                world.sql("UPDATE stage_runs SET settled_at = settled_at - INTERVAL '1 hour' WHERE id = $1", &run).await;
            }
        }
        let turn = world.turn().await;
        let question = world.site.get(&turn.run()).await["run"].take();
        assert_eq!(question["stage_id"], "land");
        assert_eq!(question["kind"], if errored { "triage" } else { "limit" });
        assert_eq!(turn.parent, 4242);
        assert_ne!(turn.channel, turn.parent);
        assert!(turn.prompt.contains(why), "{}", turn.prompt);
        assert_eq!(asked(&world).await, 0);
        let denied = answer_limit(&world.site.pool, &turn, "escalate", "lab-agent")
            .await
            .unwrap_err();
        assert_eq!(denied.context["reason"], "tool_failure_owner_only");
        world.called("land-stuck", calls * round).await;
        drop(server);

        let lines = item_lines(&world).await;
        let failed = lines.iter().filter(|line| line.contains(why)).count();
        assert_eq!(failed, round, "{lines:?}");
        assert!(
            lines
                .iter()
                .filter(|line| line.contains(why))
                .all(|line| line.contains("착지") && line.contains("멈췄어요"))
        );
        assert!(lines.iter().all(|line| !line.contains("사람의 답을")));
        assert_eq!(item_lines(&world).await, lines);
        assert_eq!(asked(&world).await, 0);
        server = world.serve(SOON);
        assert_eq!(item_lines(&world).await, lines);
        if round == 1 {
            world.answer_limit(&turn, "retry").await;
        } else {
            let refused = answer_limit(&world.site.pool, &turn, "retry", "lab-agent")
                .await
                .unwrap_err();
            assert_eq!(refused.context["reason"], "retry_refused");
            world.leave(&turn).await;
        }
    }
    drop(server);
    for change in [
        "UPDATE projects SET wake_owner = true",
        "DELETE FROM message_outbox",
    ] {
        sqlx::query(change).execute(&world.site.pool).await.unwrap();
    }
    assert!(item_lines(&world).await.is_empty());
    let woken = world.turn().await;
    world.leave(&woken).await;
    assert!(item_lines(&world).await.is_empty());
    long_ended(&world).await;
    let blocked = item_lines(&world).await;
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert!(blocked[0].contains("풀어 주세요") && blocked[0].contains(why));
    assert_eq!(item_lines(&world).await, blocked);
    assert!(world.quiet());
    server = world.serve(SOON);
    world.lift(file);
    world
        .site
        .done(
            "POST",
            "/projects/code/items/stuck/actions",
            json!({"action":"redo","stage":"land","key":"","reason":"저장 공간을 마련했습니다"}),
        )
        .await;
    let steps = world.steps("code", "stuck").await;
    assert_eq!(
        steps
            .iter()
            .filter(|step| step.starts_with("make "))
            .count(),
        1
    );
    assert_eq!(
        steps
            .iter()
            .filter(|step| step.starts_with("check "))
            .count(),
        1
    );
    assert_eq!(&steps[steps.len() - 2..], ["land passed", "verify passed"]);
    world.called("land-stuck", calls * 2 + 1).await;
    assert_eq!(asked(&world).await, 0);
    world.close(server).await;
}

async fn making(world: &mut World, wakes: &mut Vec<Turn>) -> Turn {
    loop {
        let turn = world.turn().await;
        if !turn.origin.starts_with("project-wake:") {
            let started = |run: &Value| run["state"] == "started";
            world.until(&turn.run(), "run", started).await;
            return turn;
        }
        wakes.push(turn);
    }
}

async fn build(world: &World, turn: &Turn, text: &str) {
    let tree = turn.session.as_ref().unwrap().cwd.as_ref().unwrap();
    let commit = world::git(tree, "rev-parse HEAD");
    let outputs = json!({"doc": {"text": text}, "commit": commit});
    world
        .report(turn, json!({"status": "ok", "outputs": outputs}))
        .await;
}

async fn returned_work_is_told_at_its_third_start(wake: bool, limit: usize) {
    let mut world = World::open().await;
    let mut server = world.serve(SOON);
    world
        .shaped("code", thread(), |body| {
            world::commits(body);
            body["pipeline"]["stages"][0]["limit"] = json!(limit);
            body["project"]["wake_owner"] = json!(wake);
        })
        .await;
    let repo = world.repository();
    world.add("code", "back", "제목").await;
    let third = async |world: &World| {
        let mut lines = item_lines(world).await;
        lines.retain(|line| line.contains("번째"));
        lines
    };
    let mut wakes = Vec::new();
    let turn = making(&mut world, &mut wakes).await;
    build(&world, &turn, "첫 글").await;
    for _ in 0..2 {
        let turn = making(&mut world, &mut wakes).await;
        sqlx::query(
            "INSERT INTO sessions (session_key, agent_id, status, thread_channel_id)
             VALUES ('lab:back', 'lab-agent', 'idle', $1)
             ON CONFLICT (session_key) DO UPDATE SET status = 'idle'",
        )
        .bind(turn.channel.to_string())
        .execute(&world.site.pool)
        .await
        .unwrap();
        let stop = json!({"mode": "immediate", "reason": "점검"});
        world.site.done("POST", "/projects/code/stop", stop).await;
        let stopped = |project: &Value| project["control"] == "stopped";
        world.until("/projects/code", "project", stopped).await;
        let resume = json!({"reason": "계속"});
        world
            .site
            .done("POST", "/projects/code/resume", resume)
            .await;
    }
    let turn = making(&mut world, &mut wakes).await;
    drop(server);
    assert!(third(&world).await.is_empty(), "two stops are no returns");
    server = world.serve(SOON);
    build(&world, &turn, "초안 하나").await;
    if limit == 2 {
        let question = world.question("code", "back").await;
        world.decide(&question, Some("retry")).await;
    }
    let turn = making(&mut world, &mut wakes).await;
    drop(server);
    let mut before = world.site.pool.begin().await.unwrap();
    for (told, change) in [
        (
            limit > 2,
            "WITH woken AS (DELETE FROM project_events WHERE kind = 'owner_woken')
             DELETE FROM message_outbox",
        ),
        (
            false,
            "UPDATE stage_runs SET evidence = evidence - 'returned'",
        ),
    ] {
        sqlx::query(change).execute(&mut *before).await.unwrap();
        let found = crate::db::projects::notices::pending(&mut before, "code", 10)
            .await
            .unwrap();
        let found = found.iter().any(|notice| notice.what == "returned");
        assert_eq!(found, told, "only starts reserved by this version are told");
    }
    before.rollback().await.unwrap();
    let lines = third(&world).await;
    assert_eq!(lines.len(), usize::from(limit > 2 && !wake), "{lines:?}");
    for line in &lines {
        for part in [" · 제목 · ", "구현", "3번째", "제목이 빠졌습니다"] {
            assert!(line.contains(part), "{part}: {line}");
        }
    }
    server = world.serve(SOON);
    build(&world, &turn, "초안 둘").await;
    let turn = making(&mut world, &mut wakes).await;
    if limit > 2 {
        build(&world, &turn, "초안 셋").await;
        world.question("code", "back").await;
    }
    drop(server);
    assert_eq!(third(&world).await, lines);
    while let Ok(turn) = world.try_turn() {
        wakes.push(turn);
    }
    wakes.retain(|turn| turn.prompt.contains("번째"));
    assert_eq!(wakes.len(), usize::from(limit > 2 && wake));
    for turn in &wakes {
        assert_eq!((turn.channel, turn.parent), (4242, 4242));
        assert!(turn.prompt.contains("제목이 빠졌습니다"));
    }
    drop(repo);
    world.site.close().await;
}

#[tokio::test]
async fn an_owner_who_cannot_be_woken_hides_no_other_item_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    let asks = |body: &mut Value| body["project"]["wake_owner"] = json!(true);
    world.shaped("code", thread(), asks).await;
    for id in ["one", "two"] {
        world.add("code", id, "초안").await;
        let turn = world.turn().await;
        let started = |run: &Value| run["state"] == "started";
        let run = world.until(&turn.run(), "run", started).await;
        let quiet = "UPDATE stage_runs SET check_after = NULL, started_at = started_at - INTERVAL '1 hour',
            evidence = jsonb_set(evidence, '{called_at}', to_jsonb(NOW() - INTERVAL '9 minutes')) WHERE id = $1";
        world.sql(quiet, &run).await;
    }
    drop(server);
    sqlx::query(
        "UPDATE stage_runs SET evidence = jsonb_set(evidence, '{called_at}', to_jsonb(NOW() - INTERVAL '11 minutes'))",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    world.threadless.store(true, Ordering::SeqCst);
    *world.setup_failure.lock().unwrap() = Some("담당 봇 준비 중");
    tick_engine(&world, Some(world.bots()))
        .tick(&world.site.config)
        .await
        .unwrap();
    let told: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM message_outbox WHERE reason_code = 'project_item'",
    )
    .fetch_one(&world.site.pool)
    .await
    .unwrap();
    assert_eq!(told, 0);
    assert_eq!(world.turn().await.channel, 4242);
    assert!(item_lines(&world).await.is_empty());
    assert_eq!(world.turn().await.channel, 4242);
    assert!(world.quiet());
    world.site.close().await;
}

#[tokio::test]
async fn merges_of_one_day_share_a_card_that_loses_and_repeats_none_pg() {
    let world = World::open().await;
    world.project("code", thread()).await;
    let mut items = Vec::new();
    for number in 1..=4 {
        world
            .add("code", &format!("i{number}"), &format!("일감 {number}"))
            .await;
        let path = format!("/projects/code/items/i{number}");
        let item = world.site.get(&path).await["item"].take();
        items.push(item["uid"].as_str().unwrap().parse::<Uuid>().unwrap());
    }
    let noon = (Utc::now() - TimeDelta::days(2))
        .date_naive()
        .and_hms_opt(3, 0, 0)
        .unwrap()
        .and_utc();
    let merge = async |number: usize, at: DateTime<Utc>| {
        sqlx::query(
            "INSERT INTO project_events (project_id, item_uid, kind, actor, payload, created_at)
             VALUES ('code', $1, 'item_merged', 'tester', jsonb_build_object('url', $2::text), $3)",
        )
        .bind(items[(number - 1) % 4])
        .bind(format!("https://github.com/lab/repo/pull/{number}"))
        .bind(at)
        .execute(&world.site.pool)
        .await
        .unwrap();
    };
    let cards = async || -> Vec<Vec<u64>> {
        let (one, two) = (tick_engine(&world, None), tick_engine(&world, None));
        let config = &world.site.config;
        let (one, two) = tokio::join!(one.tick(config), two.tick(config));
        one.and(two).unwrap();
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT session_notice->'items' FROM message_outbox
             WHERE reason_code = 'project_merges' ORDER BY id",
        )
        .fetch_all(&world.site.pool)
        .await
        .unwrap();
        let number = |item: &Value| {
            let url = item["url"].as_str().unwrap();
            url.rsplit('/').next().unwrap().parse().unwrap()
        };
        let numbers = |row: &Value| row.as_array().unwrap().iter().map(number).collect();
        rows.iter().map(numbers).collect()
    };
    for number in 1..=3 {
        merge(number, noon + TimeDelta::minutes(number as i64)).await;
    }
    assert_eq!(cards().await, [vec![1, 2, 3]]);
    merge(4, noon + TimeDelta::hours(13)).await;
    assert_eq!(cards().await, [vec![1, 2, 3], vec![4]], "the day is Korean");
    sqlx::query(
        "UPDATE message_outbox SET status = 'failed', session_notice = session_notice || '{\"shown\":1}'
         WHERE id = (SELECT min(id) FROM message_outbox WHERE reason_code = 'project_merges')",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    let after = cards().await;
    assert_eq!(after, [vec![1, 2, 3], vec![4], vec![2, 3]]);
    for number in 5..=16 {
        merge(number, noon + TimeDelta::minutes(number as i64)).await;
    }
    let full: Vec<_> = (2..=3).chain(5..=14).collect();
    let more = [vec![1, 2, 3], vec![4], full, vec![15, 16]];
    assert_eq!(cards().await, more, "a full card goes on in a new one");
    assert_eq!(cards().await, more);
    world.site.close().await;
}

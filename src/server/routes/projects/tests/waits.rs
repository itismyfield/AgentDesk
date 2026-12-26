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
use crate::db::turns::TerminalOutcome;
use crate::services::discord::pg_wakeup::FALLBACK;
use crate::services::provider_usage::snapshots::refresh_provider_pressure_from_db;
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
    let world = World::open().await;
    let server = world.serve(FALLBACK);
    world.shaped("code", headless(), strict).await;
    let mut asked = Vec::new();
    for id in ["accept", "retry", "stop"] {
        world.add("code", id, "제목").await;
        asked.push(world.question("code", id).await);
    }
    world
        .site
        .done(
            "POST",
            "/projects/code/items",
            json!({
                "id":"dependent", "title":"대기", "priority":"1",
                "acceptance":[{"id":"one","text":"끝"}], "depends_on":["stop"]
            }),
        )
        .await;
    let context = world.request(&asked[0]).await.context;
    assert_eq!(
        context,
        "실패했습니다.\n멈췄습니다.\n다음 작업에 필요합니다.\n재시도를 권합니다."
    );
    world.add("code", "free", "초안").await;
    assert_eq!(world.steps("code", "free").await, PASSED);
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
        let whole = [&["make rejected", "check failed"][..], &then].concat();
        assert_eq!(world.trace("code", id, status).await, whole, "{id}");
        world.called(&format!("lane-{id}"), made).await;
    }
    let dependent = world.site.get("/projects/code/items/dependent").await["item"].take();
    assert!(world.runs(&dependent).await.is_empty());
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
    world.add("code", "witness", "초안").await;
    assert_eq!(world.steps("code", "witness").await, PASSED);
    world.status("code", "stop", "failed").await;
    assert_eq!(world.runs(&failed).await, before);
    assert!(world.runs(&dependent).await.is_empty());
    world.called("lane-stop", 1).await;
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
    world.shaped("code", headless(), |body| {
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
    world.answers(
        "lane-draft",
        &json!({"status":"ok","outputs":{"doc":{"text":"초안"}}}),
    );
    world.add("code", "draft", "제목").await;
    let first = world.turn().await;
    world.answer_limit(&first, "retry").await;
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
    let approval = world.turn().await;
    world.answer_limit(&approval, "escalate").await;
    assert_eq!(world.question("code", "ready").await["stage_id"], "approve");
    let item = world.status("code", "draft", "needs_decision").await;
    assert_eq!(item["pending"]["text"], "담당 에이전트의 판단을 기다려요");

    world
        .shaped("built", headless(), |body| {
            strict(body);
            world::commits(body);
        })
        .await;
    world.answers("lane-change", &world::built());
    world.add("built", "change", "제목").await;
    let limit = world.turn().await;
    world.answer_limit(&limit, "escalate").await;
    assert_eq!(world.question("built", "change").await["kind"], "limit");
    world.close(server).await;
}

#[tokio::test]
async fn repeated_failure_asks_assigned_agent_before_retry_or_escalation_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world
        .shaped("code", headless(), |body| {
            strict(body);
            body["pipeline"]["stages"][0]["limit"] = json!(3);
        })
        .await;
    for id in ["retry", "escalate", "foreign", "silent"] {
        world.answers(
            &format!("lane-{id}"),
            &json!({"status":"ok",
            "outputs":{"doc":{"text":"초안"}},"handle":{"session":id}}),
        );
        let item = json!({"id":id, "title":"제목", "body":"src/check.rs 확인", "priority":"1",
            "acceptance":[{"id":"one","text":"끝"}]});
        world.site.done("POST", "/projects/code/items", item).await;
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
            world.status("code", id, "needs_decision").await;
            world.add("code", "witness", "초안").await;
            world.status("code", "witness", "done").await;
            let next = world.turn().await;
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
            let calls = world.called("lane-retry", 6).await;
            let feedback = reasons(&calls[3]["runs"][0]);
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
            world.add("code", &witness, "초안").await;
            world.status("code", &witness, "done").await;
            world.status("code", id, "needs_decision").await;
            assert_eq!(asked().fetch_one(&world.site.pool).await.unwrap(), 0);
            assert_eq!(rejected(&world.runs(&item).await), 3);
            assert!(world.quiet());
        }
    }
    world.close(server).await;
}

#[tokio::test]
async fn item_list_shows_the_pending_agent_question_and_clears_it_on_escalation_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world.shaped("code", headless(), strict).await;
    world.answers(
        "lane-open",
        &json!({"status":"ok", "outputs":{"doc":{"text":"초안"}},"handle":{"session":"open"}}),
    );
    world.add("code", "open", "제목").await;
    let turn = world.turn().await;
    let listed = "/projects/code/items?waiting=true";
    let has = |items: &Value, reason: &str| {
        items.as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["id"] == "open" && row["waiting"]["reason"] == reason)
        })
    };
    let rows = world
        .until(listed, "items", |rows| has(rows, "agent_question"))
        .await;
    let item = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "open")
        .unwrap();
    let waiting = &item["waiting"];
    assert!(waiting["decision_request_id"].is_null());
    let text = waiting["text"].as_str().unwrap();
    assert!(text.contains("담당 에이전트: lab-agent"));
    assert!(text.contains("질문: 구현 단계"));
    let asked_at: DateTime<Utc> = text
        .lines()
        .find_map(|line| {
            line.strip_prefix("물은 시각: ")
                .map(|at| at.parse().unwrap())
        })
        .unwrap();
    let item = world.status("code", "open", "needs_decision").await;
    let runs = world.runs(&item).await;
    let run = runs.iter().find(|run| run["kind"] == "limit").unwrap();
    assert_eq!(asked_at, at(&run["evidence"]["limit_review"]["sent_at"]));
    world.answer_limit(&turn, "escalate").await;
    world.question("code", "open").await;
    let rows = world
        .until(listed, "items", |rows| has(rows, "approval"))
        .await;
    assert!(!has(&rows, "agent_question"));
    world.close(server).await;
}

#[tokio::test]
async fn a_sent_pre_thread_limit_is_resumed_on_upgrade_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world.shaped("code", headless(), strict).await;
    world.add("code", "fix", "제목").await;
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
    let mut world = manual_limits().await;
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
    let alerts = "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'project_engine'";
    let alerts = sqlx::query_scalar::<_, i64>(alerts).fetch_one(&world.site.pool);
    assert_eq!(alerts.await.unwrap(), 0);
    world.answer_limit(&retry, "retry").await;
    world.status("code", "fix", "done").await;
    world.close(server).await;
}

#[tokio::test]
async fn an_owner_must_complete_the_decision_and_repeated_submissions_post_once_pg() {
    let mut world = manual_limits().await;
    let server = world.serve(SOON);
    world.shaped("code", headless(), strict).await;
    world.add("code", "fix", "제목").await;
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
    world.shaped("code", headless(), strict).await;
    world.add("code", "fix", "제목").await;
    let first = world.turn().await;
    assert_eq!(first.parent, 4242);
    let patch = json!({"expected_revision":1, "decision_agent":"loose"});
    world.site.done("PATCH", "/projects/code", patch).await;
    assert_eq!(world.turn().await.parent, 4343);
    sqlx::query("UPDATE agents SET provider = 'codex' WHERE id = 'loose'")
        .execute(&world.site.pool)
        .await
        .unwrap();
    world.add("code", "free", "초안").await;
    world.status("code", "free", "done").await;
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
    use crate::services::discord::queue_io::input_owner::{
        admission::{Admission as OwnerAdmission, admit_with_context},
        drive::grant_stalled_for_tests,
        start::original,
    };
    use crate::services::discord::runtime_store::allocate_and_publish_process_generation_for_tests;
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::routines::discord_port::RoutineTurnStartRequest;
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, QueuePersistenceContext};
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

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
    world.shaped("code", headless(), strict).await;
    world.add("code", "fix", "제목").await;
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
    world.called("lane-fix", 1).await;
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

#[tokio::test]
async fn a_person_sees_a_picture_of_each_draft_to_pick_or_accept_pg() {
    const SMALL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR42mMwBAAAMwAyxxqb7AAAAABJRU5ErkJggg==";
    const WHOLE: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let world = World::open().await;
    let server = world.serve(FALLBACK);
    let [preview, picture] = [SMALL, WHOLE].map(|by| STANDARD.decode(by).unwrap());
    let put = async |bytes: &[u8]| {
        let path = world.tools.path().join("result");
        std::fs::write(&path, bytes).unwrap();
        let put = "agentdesk project artifact put --agent lab-agent --media image/png";
        let (_, stored) = world.cli(&format!("{put} {}", path.display())).await;
        stored["artifact"]["hash"].as_str().unwrap().to_owned()
    };
    let (small, whole) = (put(&preview).await, put(&picture).await);
    let (drawn, words) = (put(b"drawn").await, put(b"words").await);
    let nowhere = format!("sha256:{}", "0".repeat(64));
    let seen = json!({"outputs": {"doc": drawn}, "preview": small});
    let text = json!({"outputs": {"doc": words}});
    let lost = json!({"outputs": {"doc": words}, "preview": nowhere});
    let art = json!([seen, {"outputs": {"doc": whole}}, lost]);
    for (id, drafts) in [("art", art), ("text", json!([text, seen]))] {
        let report = json!({"status": "ok", "candidates": drafts});
        world.answers(&format!("lane-{id}"), &report);
    }
    let by_a_person = |body: &mut Value| {
        body["pipeline"]["stages"] = json!([
            {"id": "make", "name": "구현", "run": {"agent": "writer", "brief": "그린다"},
             "outputs": {"doc": "file"}, "candidates": 3, "limit": 1,
             "on_limit": ["retry", "accept", "stop"]},
            {"id": "check", "name": "고르기", "judges": "make", "run": {"decision": {
                "ask": "어느 것을 쓸까요?",
                "options": [{"key": "again", "label": "다시", "result": "fail"}]}}}]);
    };
    world.shaped("code", headless(), by_a_person).await;
    world.add("code", "art", "제목").await;
    world.add("code", "text", "제목").await;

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
    let made = json!({"status": "ok", "candidates": [{"outputs": {"doc": doc}}]});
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
    assert_eq!(form["pick"], "");
    let marks = json!({(name): {"measures": {"score": 1}}});
    world.answers("check-fix", &json!({"status": "ok", "candidates": marks}));
    world.lift("check-fix.hold");
    let question = world.question("code", "fix").await;
    world.decide(&question, Some("pick")).await;
    let steps = world.steps("code", "fix").await;
    assert_eq!(steps, ["make passed", "check passed", "pick passed"]);
    world.close(server).await;
}

#[tokio::test]
async fn a_person_decides_a_stage_the_coordinator_started_pg() {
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
    let owner = "/projects/code/stages/check/owner";
    let own = json!({"owner": "coord", "reason": "이관"});
    world.site.done("PUT", owner, own).await;
    world.add("code", "fix", "초안").await;
    let ready = |next: &Value| next[0]["stage_id"] == "check";
    let next = "/projects/code/next?owner=coord";
    world.until(next, "next", ready).await;
    let start = json!({"stage": "check"});
    let runs = "/projects/code/items/fix/runs";
    world.site.done("POST", runs, start).await;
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
            {"key":"stop", "label":"중단", "recommendation_percent":50}]});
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
            assert!(world.calls(&format!("lane-{id}")).is_empty(), "{id}");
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
    assert!(world.quiet());
    world.site.close().await;
}

#[tokio::test]
async fn a_question_that_cannot_be_posted_is_tried_again_less_and_less_often_pg() {
    let world = World::open().await;
    let server = world.serve(SOON);
    world.shaped("code", headless(), strict).await;
    let channel = async |id: Option<&str>| {
        let change = "UPDATE agents SET discord_channel_id = $1 WHERE id = 'lab-agent'";
        let changed = sqlx::query(change).bind(id).execute(&world.site.pool);
        changed.await.unwrap();
    };
    channel(None).await;
    world.add("code", "fix", "제목").await;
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
        let told = async || {
            let alerts = "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'project_engine'";
            let alerts = sqlx::query_scalar::<_, i64>(alerts).fetch_one(&world.site.pool);
            match alerts.await.unwrap() {
                alerts if alerts == i64::from(minutes >= 15) => Ok(()),
                alerts => Err(format!("{alerts} alerts after {minutes} minutes")),
            }
        };
        poll_within(told, WAIT_CAP, "one alert").await.unwrap();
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
        world.shaped(mode, headless(), strict).await;
        world.add(mode, &asks, "제목").await;
        let question = world.question(mode, &asks).await;
        world.add(mode, &works, "초안").await;
        world.called(&format!("land-{works}"), 1).await;
        world.add(mode, &late, "초안").await;
        let path = format!("/projects/{mode}");
        let stop = json!({"mode": mode, "reason": "점검"});
        let stopping = world.site.done("POST", &format!("{path}/stop"), stop).await;
        assert_eq!(stopping["project"]["control"], "stopping");
        if mode == "finish" {
            world.lift(&hold);
        }
        let stopped = |project: &Value| project["control"] == "stopped";
        world.until(&path, "project", stopped).await;
        world.pass("other", &format!("{mode}-probe")).await;
        let steps = world.trace(mode, &works, "running").await;
        assert_eq!(steps, ["make passed", "check passed", ended]);
        assert!(world.calls(&format!("lane-{late}")).is_empty());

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
                "depends_on":["a"]
            }),
        )
        .await;
    let a_path = "/projects/graph/items/a";
    let revision = world.site.get(a_path).await["item"]["revision"].take();
    for (dependency, why) in [
        ("b", "dependency_cycle"),
        ("missing", "dependency_not_found"),
    ] {
        let patch = json!({"expected_revision":revision,"depends_on":[dependency]});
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
    assert!(world.runs(&waiting).await.is_empty());
    assert!(world.quiet());
    world.lift("land-a.hold");
    let b = world.turn().await;
    assert_eq!(world.write(&b).await["item"]["id"], "b");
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
    assert_eq!(
        world
            .runs(&waiting)
            .await
            .iter()
            .filter(|r| r["stage_id"] == "make")
            .count(),
        1
    );
    assert!(world.quiet());
    world.close(server).await;
}

#[tokio::test]
async fn related_turns_but_not_management_or_historical_sessions_block_graph_edits_pg() {
    for mode in ["finish", "immediate"] {
        let mut world = World::open().await;
        world.project("gated", thread()).await;
        world.add("gated", "work", "초안").await;
        let server = world.serve(SOON);
        let turn = world.turn().await;
        world
            .until(&turn.run(), "run", |r| r["state"] == "started")
            .await;
        drop(server);
        let path = "/projects/gated/pipeline";
        let definition =
            world.site.get("/projects/gated/pipeline/revisions/1").await["pipeline"]["definition"]
                .take();
        let save = json!({"definition":definition,"expected_revision":1,"reason":"구조 변경"});
        world
            .site
            .send("PUT", path, save.clone())
            .await
            .refused(409, "project_session_live");
        for (key, agent, status) in [
            ("work", "lab-agent", "idle"),
            ("control", "loose", "idle"),
            ("old", "lab-agent", "disconnected"),
        ] {
            sqlx::query("INSERT INTO sessions (session_key,agent_id,status,thread_channel_id) VALUES ($1,$2,$3,$4)")
                .bind(key).bind(agent).bind(status).bind(turn.channel.to_string()).execute(&world.site.pool).await.unwrap();
        }
        let stop = |kind: &str| json!({"mode":kind,"reason":"정리"});
        let res = world
            .site
            .done("POST", "/projects/gated/stop", stop("finish"))
            .await;
        assert_eq!(res["project"]["control"], "stopping");
        if mode == "immediate" {
            let stronger = world
                .site
                .done("POST", "/projects/gated/stop", stop(mode))
                .await;
            assert_eq!(stronger["project"]["stop_mode"], mode);
        }
        world
            .site
            .send("PUT", path, save.clone())
            .await
            .refused(409, "project_stopping");
        if mode == "finish" {
            world.write(&turn).await;
        }
        let server = world.serve(SOON);
        world
            .until("/projects/gated", "project", |p| p["control"] == "stopped")
            .await;
        let owned: Vec<(String, String)> =
            sqlx::query_as("SELECT session_key,status FROM sessions WHERE session_key IN ('work','old','control') ORDER BY session_key")
                .fetch_all(&world.site.pool)
                .await
                .unwrap();
        assert_eq!(
            owned,
            [
                ("control".to_owned(), "idle".to_owned()),
                ("old".to_owned(), "disconnected".to_owned()),
                ("work".to_owned(), "disconnected".to_owned())
            ]
        );
        world.site.done("PUT", path, save).await;
        world.close(server).await;
    }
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
    for mode in ["finish", "immediate"] {
        let (path, land) = (format!("/projects/{mode}"), format!("land-{mode}"));
        let hold = format!("{land}.hold");
        world.flag(&hold);
        world.project(mode, headless()).await;
        world.add(mode, mode, "초안").await;
        world.called(&land, 1).await;
        drop(server);
        let stop = json!({"mode": mode, "reason": "점검"});
        world.site.done("POST", &format!("{path}/stop"), stop).await;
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
        let question = world.question(mode, mode).await;
        world.called(&land, 1).await;
        world.decide(&question, Some("retry")).await;
        world.status(mode, mode, "done").await;
        world.called(&land, 2).await;
    }
    world.close(server).await;
}

#[tokio::test]
async fn an_immediate_stop_ends_turns_and_lanes_and_closes_their_sessions_pg() {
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
    let mut later = pending(json!({"session": "lane"}));
    later["check_after_s"] = json!(3600);
    let rests = |runs: &Value| !runs[0]["check_after"].is_null();
    let told = |runs: &Value| runs[0]["evidence"]["cancel"] == true;
    for id in ["thread", "resting", "busy"] {
        let (path, lane) = (format!("/projects/{id}"), format!("lane-{id}"));
        let hold = format!("{lane}.hold");
        if id != "thread" {
            world.answers(&lane, &later);
            world.flag(&hold);
            world.project(id, headless()).await;
            world.add(id, id, "초안").await;
            world.called(&lane, 1).await;
        }
        if id == "resting" {
            world.lift(&hold);
            world.until("/project-runs", "runs", rests).await;
        }
        let stop = json!({"mode": "immediate", "reason": "점검"});
        world.site.done("POST", &format!("{path}/stop"), stop).await;
        if id == "busy" {
            world.until("/project-runs", "runs", told).await;
            world.lift(&hold);
        }
        let stopped = |project: &Value| project["control"] == "stopped";
        world.until(&path, "project", stopped).await;
        assert_eq!(world.trace(id, id, "running").await, ["make cancelled"]);
        let calls = world.calls(&lane);
        let modes: Vec<_> = calls.iter().map(|by| &by["mode"]).collect();
        let whole = ["run", "cancel"].iter().filter(|_| id != "thread");
        assert_eq!(modes, whole.collect::<Vec<_>>(), "{id}");
    }
    let open = "SELECT COUNT(*) FROM sessions WHERE status <> 'disconnected'";
    let open: i64 = sqlx::query_scalar(open)
        .fetch_one(&world.site.pool)
        .await
        .unwrap();
    assert_eq!(open, 0);
    world.close(server).await;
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
    world.answer_limit(&owner, "escalate").await;
    world.question("limit", "fix").await;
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
    for project in ["code", "tools"] {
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
        ("code", "urgent"),
        ("tools", "newer"),
    ] {
        let turn = world.turn().await;
        assert!(turn.prompt.contains(id), "{id}: {}", turn.prompt);
        if let Some((project, id)) = before.replace((project, id)) {
            world.status(project, id, "done").await;
        }
        if id == "holder" {
            world.rank("code", "later", "초안", "1").await;
            world.rank("code", "soon", "초안", "0'").await;
            world.rank("tools", "newer", "초안", "1").await;
            world.decide(&question, Some("a")).await;
            world.waits("tools", "asker", "agent_runs_full").await;
        }
        if id == "later" {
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
    world.lift("land-fix.broken");
    let later = "UPDATE stage_runs SET settled_at = settled_at - INTERVAL '1 hour' WHERE id = $1";
    world.sql(later, &broken).await;
    let steps = world.steps("code", "fix").await;
    let whole = [&PASSED[..2], &["land errored"], &PASSED[2..]].concat();
    assert_eq!(steps, whole);
    world.called("land-fix", 2).await;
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
async fn a_lane_out_of_reach_is_waited_for_and_a_poor_report_is_refused_once_pg() {
    let world = World::open().await;
    let server = world.serve(SOON);
    world.project("code", headless()).await;
    world.answers("lane-lost", &Value::Null);
    world.add("code", "lost", "초안").await;
    let doubted = |runs: &Value| runs[0]["state"] == "unknown";
    let runs = world.until("/project-runs", "runs", doubted).await;
    world.lift("lane-lost.answer");
    world.sql(DUE, &runs[0]).await;
    assert_eq!(world.steps("code", "lost").await, PASSED);
    let calls = world.called("lane-lost", 2).await;
    assert_eq!(calls[1]["runs"][0]["resume"], true);

    let limits = json!({"a": "2099-01-01T00:00:00Z"});
    let handle = json!({"session": "poor", "account": "a", "blocked": limits});
    world.answers("lane-poor", &pending(handle));
    world.add("code", "poor", "초안").await;
    world.reached("lane-poor", 1).await;
    world.answers("lane-poor", &json!({"status": "ok"}));
    world.waits("code", "poor", "retry_after").await;
    let steps = world.trace("code", "poor", "running").await;
    assert_eq!(steps, ["make errored"]);
    let mut calls = world.calls("lane-poor");
    let asked = calls.pop().unwrap();
    assert!(calls.iter().all(|by| by["mode"] == "run"), "{calls:?}");
    assert_eq!(asked["mode"], "ask");
    let said = asked["say"].as_str().unwrap();
    assert!(said.starts_with("outputs_mismatch"), "{said}");

    world.add("code", "next", "초안").await;
    assert_eq!(world.steps("code", "next").await, PASSED);
    let next = world.called("lane-next", 1).await;
    assert_eq!(next[0]["accounts"]["blocked"], limits);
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
async fn an_agent_decides_about_a_stuck_run_only_after_its_evaluation_pg() {
    const WHY: &str = "착지할 수 없는 변경입니다";
    let rule = |source: &mut Value| source["projects"]["judge_eval"] = json!({"min_samples": 6});
    let mut world = World::with(rule).await;
    let server = world.serve(SOON);
    let watched = |body: &mut Value| {
        body["pipeline"]["roles"]["triage"] = json!([thread()]);
        body["pipeline"]["stages"][2]["timeout_min"] = json!(30);
    };
    let picks =
        |pick: &Value| json!({"status": "ok", "pick": pick, "stage": "make", "reason": WHY});
    world.flag("land-fix.hold");
    world.shaped("code", thread(), watched).await;
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    world.write(&turn).await;
    world.called("land-fix", 1).await;
    let item = world.status("code", "fix", "running").await;
    let stuck = world.runs(&item).await.pop().unwrap();
    world.sql(OVERDUE, &stuck).await;
    let question = world.question("code", "fix").await;
    assert_eq!(question["target_run_id"], stuck["id"]);
    world.decide(&question, Some("retry")).await;
    world.called("land-fix", 2).await;

    let sample = |pick: &str| {
        json!({
            "item": {"title": pick, "acceptance": [{"id": "done", "text": "된다"}]},
            "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "초안"}}}},
            "stuck": "디스크가 찼습니다", "expected": pick})
    };
    let samples = [vec![sample("return_to"); 5], vec![sample("retry_stage")]].concat();
    let asked = json!({"stage": "land", "candidate": thread(), "samples": samples});
    let evals = "/projects/code/evals";
    world.site.done("POST", evals, asked).await;
    for _ in 0..6 {
        let turn = world.turn().await;
        let work = world.work(&turn).await;
        assert_eq!(work["why"], json!(["디스크가 찼습니다"]));
        let picked = picks(&work["item"]["title"]);
        world.report_as("claude-opus-5-6", &turn, picked).await;
    }
    let passed = |evals: &Value| evals[0]["payload"]["agreement"] == 1.0;
    world.until(evals, "evals", passed).await;

    let item = world.status("code", "fix", "running").await;
    let stuck = world.runs(&item).await.pop().unwrap();
    world.sql(OVERDUE, &stuck).await;
    let turn = world.turn().await;
    let why = &world.work(&turn).await["why"][0];
    assert_eq!(*why, "정한 시간 30분을 넘겼습니다.");
    world.report(&turn, picks(&json!("return_to"))).await;
    let turn = world.turn().await;
    let path = format!("/project-runs/{}", stuck["id"].as_str().unwrap());
    let ended = |run: &Value| run["outcome"] == "cancelled";
    world.until(&path, "run", ended).await;
    world.lift("land-fix.hold");
    assert_eq!(reasons(&world.write(&turn).await), [WHY]);
    let stopped = ["land cancelled", "land granted"];
    let begun = ["make rejected", "check passed"];
    let whole = [&begun[..], &stopped, &stopped, &PASSED].concat();
    assert_eq!(world.steps("code", "fix").await, whole);
    world.close(server).await;
}

fn reviewer(body: &mut Value, by: Value) {
    body["pipeline"]["roles"]["reviewer"] = json!([by]);
    body["pipeline"]["stages"][1] = json!({
        "id": "check", "name": "검사", "judges": "make", "criteria": "acceptance",
        "run": {"agent": "reviewer", "brief": "제목의 말이 들어 있는지 본다"}});
}

async fn commit_review(world: &World, by: Value) {
    let judged = |body: &mut Value| {
        world::commits(body);
        reviewer(body, by.clone());
    };
    let writer = if by["provider"] == "claude" {
        world.channels(json!({"codex":"4343"})).await;
        json!({"agent":"lab-agent","provider":"codex"})
    } else {
        thread()
    };
    world.shaped("code", writer, judged).await;
}

async fn check_commit(world: &mut World) {
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    world.report(&turn, world::built()).await;
    assert_eq!(world.steps("code", "fix").await, PASSED);
}

#[tokio::test]
async fn commit_review_starts_without_an_evaluation_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    commit_review(&world, headless()).await;
    let repo = world.repository();
    check_commit(&mut world).await;
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn commit_review_returns_to_server_after_a_failed_evaluation_pg() {
    let mut world = World::with(|source| {
        world::also_codex(source);
        source["projects"]["judge_eval"] = json!({"min_samples": 5});
    })
    .await;
    let server = world.serve(SOON);
    commit_review(&world, world::codex()).await;
    let sample = json!({
        "item": {"title": "초안", "acceptance": [{"id": "done", "text": "된다"}]},
        "reports": {"make": world::built()}, "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": world::codex(), "samples": vec![sample; 5]});
    let evals = "/projects/code/evals";
    world.site.done("POST", evals, asked).await;
    let result = world.until(evals, "evals", |list| !list[0].is_null()).await;
    assert_eq!(result[0]["payload"]["false_pass"], 5);
    for owner in ["coord", "server"] {
        let body = json!({"owner": owner, "reason": "주인 변경"});
        world
            .site
            .done("PUT", "/projects/code/stages/check/owner", body)
            .await;
    }
    let repo = world.repository();
    check_commit(&mut world).await;
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn a_judge_sees_item_acceptance_but_answers_only_listed_criteria_pg() {
    let world = World::open().await;
    let server = world.serve(SOON);
    let criteria = json!([{"id": "proof", "text": "완료 기준마다 코드나 시험 근거가 있다"}]);
    let acceptance = json!([
        {"id": "log", "text": "지우기 전에 지울 대상 목록을 로그로 남긴다"},
        {"id": "keep", "text": "보호된 파일은 남긴다"}
    ]);
    let judged = |body: &mut Value| {
        body["pipeline"]["roles"]["reviewer"] = json!([headless()]);
        body["pipeline"]["stages"][1] = json!({
            "id": "check", "name": "검사", "judges": "make", "criteria": criteria,
            "run": {"agent": "reviewer", "brief": "근거를 확인한다"}});
    };
    world.shaped("code", thread(), judged).await;
    let sample = json!({
        "item": {"title": "정리", "body": "오래된 파일을 지운다", "acceptance": acceptance},
        "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "삭제"}}}},
        "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": headless(), "samples": [sample]});
    let batch = world.site.done("POST", "/projects/code/evals", asked).await;
    let lane = format!("lane-eval-{}-0", &batch["batch"].as_str().unwrap()[..8]);
    let calls = world.called(&lane, 1).await;
    let run = &calls[0]["runs"][0];
    let id = run["run_id"].as_str().unwrap();
    let (_, shown) = world.cli(&format!("agentdesk project run show {id}")).await;
    for work in [run, &shown["work"]] {
        assert_eq!(work["item"]["acceptance"], acceptance);
        assert_eq!(work["criteria"], criteria);
        let marks = work["submit"]["criteria"].as_array().unwrap();
        assert_eq!(marks.len(), 1);
        assert_eq!(marks[0]["id"], "proof");
    }
    world.close(server).await;
}

#[tokio::test]
async fn a_judge_works_only_after_its_evaluation_pg() {
    let rule = |source: &mut Value| {
        source["projects"]["judge_eval"] = json!({"min_samples": 6});
        source["projects"]["max_agent_runs"] = json!(2);
        source["projects"]["resources"]["lane"] = json!(2);
    };
    let mut world = World::with(rule).await;
    let server = world.serve(FALLBACK);
    let mut top = headless();
    top["level"] = json!("top");
    let judged = |body: &mut Value| {
        body["project"]["max_active_items"] = json!(2);
        let pipeline = &mut body["pipeline"];
        pipeline["roles"]["reviewer"] = json!([headless(), top]);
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
    let (evals, owner) = ("/projects/code/evals", "/projects/code/stages/check/owner");
    let own = json!({"owner": "server", "reason": "맡긴다"});
    let shadow = json!({"owner": "coord", "reason": "그림자"});
    let asked = |samples: Vec<Value>| json!({"stage": "check", "candidate": headless(), "samples": samples});
    let mut unproven = sample("초안", "pass");
    unproven["proof"] = json!({"closed_at": Utc::now()});
    let refused = world.site.send("POST", evals, asked(vec![unproven])).await;
    refused.refused(422, "sample_invalid");
    for (done, (caught, fooled, good)) in [(4, 0, 2), (3, 2, 6), (5, 0, 1)].into_iter().enumerate()
    {
        world.waits("code", "fix", "judge_not_evaluated").await;
        let refused = world.site.send("PUT", owner, own.clone()).await;
        refused.refused(409, "judge_not_evaluated");
        if done == 2 {
            world.site.done("PUT", owner, shadow.clone()).await;
        }
        let samples = [
            vec![sample("제목", "fail"); caught],
            vec![sample("초안", "fail"); fooled],
            vec![sample("초안", "pass"); good],
        ];
        world
            .site
            .done("POST", evals, asked(samples.concat()))
            .await;
        let listed = |evals: &Value| evals.as_array().unwrap().len() > done;
        let result = world.until(evals, "evals", listed).await[done]["payload"].take();
        assert_eq!(
            (&result["bad"], &result["false_pass"]),
            (&json!(caught + fooled), &json!(fooled))
        );
    }
    world.site.done("PUT", owner, own).await;
    let steps = world.steps("code", "fix").await;
    let whole = [&["make passed", "check not_skipped"][..], &PASSED[1..]].concat();
    assert_eq!(steps, whole);
    world.called("skip-fix", 1).await;
    let fix = world.status("code", "fix", "done").await;
    let would = json!(
        crate::db::projects::events::list(&world.site.pool, "code", Some("would_start"), 0)
            .await
            .unwrap()
    );
    let would = would.as_array().unwrap().iter();
    assert!(would.clone().count() > 0);
    assert!(would.clone().all(|by| by["item_uid"] == fix["uid"]));
    let runs = world.site.get("/project-runs?stage=land").await;
    assert_eq!(runs["runs"].as_array().unwrap().len(), 2);
    for id in ["first-review", "other-review"] {
        world.flag(&format!("lane-{id}.hold"));
        world.add("code", id, "초안").await;
    }
    let (one, two) = (world.turn().await, world.turn().await);
    for turn in [&one, &two] {
        world.write(turn).await;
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
    for id in ["first-review", "other-review"] {
        let review = world.called(&format!("lane-{id}"), 1).await;
        assert_eq!(review[0]["runs"][0]["stage"]["id"], "check");
    }
    for id in ["first-review", "other-review"] {
        world.lift(&format!("lane-{id}.hold"));
    }
    for id in ["first-review", "other-review"] {
        assert_eq!(world.steps("code", id).await, whole);
    }
    let mut graded = asked(vec![sample("제목", "fail")]);
    graded["candidate"] = top.clone();
    world.site.done("POST", evals, graded).await;
    let listed = |evals: &Value| evals.as_array().unwrap().len() == 4;
    let result = world.until(evals, "evals", listed).await[3]["payload"].take();
    assert_eq!(result["candidate"]["level"], "top");
    let mut plain = asked(vec![sample("제목", "fail")]);
    plain["samples"][0]["item"]["level"] = json!("top");
    world.site.done("POST", evals, plain).await;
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
    let marks = |pass: bool| {
        let mark = json!({"id": "done", "pass": pass, "reason": "빠졌습니다"});
        json!({"status": "ok", "criteria": [mark]})
    };
    let sample = json!({
        "item": {"title": "제목", "acceptance": [{"id": "done", "text": "된다"}]},
        "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "초안"}}}},
        "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": thread(), "samples": vec![sample; 5]});
    world.site.done("POST", "/projects/code/evals", asked).await;
    for _ in 0..5 {
        let turn = world.turn().await;
        world.report_as("model-a", &turn, marks(false)).await;
    }
    let passed = |evals: &Value| evals[0]["payload"]["agreement"] == 1.0;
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
    assert_eq!(evals[0]["payload"]["model"], "model-a");
    world.close(server).await;
}

#[tokio::test]
async fn a_cancelled_sample_is_answered_and_stays_off_the_board_pg() {
    let world = World::open().await;
    let judged = |body: &mut Value| reviewer(body, headless());
    world.shaped("code", thread(), judged).await;
    let sample = json!({
        "item": {"title": "제목", "acceptance": [{"id": "done", "text": "된다"}]},
        "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "초안"}}}},
        "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": headless(), "samples": [sample]});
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
    let judged = |body: &mut Value| reviewer(body, headless());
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
        let asked = json!({"stage": "check", "candidate": headless(), "samples": [sample]});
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
    assert!(world.calls("lane-fix").is_empty());
    world.decide(&question, Some("b")).await;
    let steps = world.steps("code", "fix").await;
    assert_eq!(steps, [&["make granted"][..], &PASSED].concat());
    let lane = world.called("lane-fix", 1).await;
    assert_eq!(reasons(&lane[0]["runs"][0]), ["둘째"]);
    world.close(server).await;
}

#[tokio::test]
async fn project_item_redo_sends_one_stage_back_with_its_reason_pg() {
    let world = World::open().await;
    let server = world.serve(FALLBACK);
    world.project("code", headless()).await;
    world.add("code", "fix", "초안").await;
    assert_eq!(world.steps("code", "fix").await, PASSED);
    let redo = "agentdesk project item redo code fix --agent lab-agent --reason 다시";
    let (status, refused) = world.cli(&format!("{redo} --stage make --key s02")).await;
    let reason = &refused["context"]["reason"];
    assert_eq!((status, reason), (422, &json!("nothing_to_redo")));
    let (status, shown) = world.cli(&format!("{redo} --stage make")).await;
    assert_eq!(status, 200, "{shown}");
    let steps = world.steps("code", "fix").await;
    let again = [&["make rejected"][..], &PASSED[1..], &PASSED].concat();
    assert_eq!(steps, again);
    let lane = world.called("lane-fix", 2).await;
    assert_eq!(reasons(&lane[1]["runs"][0]), ["다시"]);
    let noted = "SELECT actor, payload FROM project_events WHERE kind = 'item_action'";
    let noted: (String, Value) = sqlx::query_as(noted)
        .fetch_one(&world.site.pool)
        .await
        .unwrap();
    let sent = json!({"action": "redo", "stage": "make", "key": "", "reason": "다시"});
    assert_eq!(noted, ("lab-agent".to_owned(), sent));
    world.close(server).await;
}

#[tokio::test]
async fn project_item_wait_sends_the_agent_and_current_revision_pg() {
    let world = World::open().await;
    world.project("code", headless()).await;
    world.add("code", "fix", "고침").await;
    let wait = "agentdesk project item wait code fix --agent lab-agent";
    let condition = json!({"kind": "after", "at": "2099-01-01T00:00:00Z"});
    let (status, shown) = world
        .cli(&format!(
            "{wait} --reason blocked --text 열쇠 --condition {condition}"
        ))
        .await;
    let held = json!({"reason": "blocked", "text": "열쇠", "decision_request_id": null, "condition": condition});
    assert_eq!((status, &shown["item"]["waiting"]), (200, &held));
    let actor = "SELECT actor FROM project_events WHERE kind = 'item_waiting'";
    let actor: String = sqlx::query_scalar(actor)
        .fetch_one(&world.site.pool)
        .await
        .unwrap();
    assert_eq!(actor, "lab-agent");
    let (status, shown) = world.cli(&format!("{wait} --clear")).await;
    assert_eq!((status, &shown["item"]["waiting"]), (200, &Value::Null));
    world.site.close().await;
}

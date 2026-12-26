use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use chrono::{DateTime, Utc};
use tokio::sync::watch;

use super::world::{
    CommentFault, PASSED, SOON, World, actual_lane_finished, actual_lane_kill, actual_lane_maker,
    also_codex, codex, headless, lane_contract, pending, reasons, registered_lanes, thread,
};
use super::*;
use crate::config_live_reload::install;
use crate::db::global_stop;
use crate::db::projects::events;
use crate::services::discord::pg_wakeup::FALLBACK;
use crate::services::project_engine::Engine;
use crate::services::provider_usage::snapshots::refresh_provider_pressure_from_db;

const MISSED: [&str; 4] = [
    "make rejected",
    "check passed",
    "land passed",
    "verify failed",
];

#[tokio::test]
async fn an_item_moves_from_making_to_verifying_on_its_own_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    world.project("code", thread()).await;
    world.add("code", "talks", "초안").await;
    let turn = world.turn().await;
    assert_eq!(turn.channel, 5000);
    let forged = json!({"token": "0", "report": {"status": "ok"}});
    let path = format!("{}/result", turn.run());
    let forged = world.site.send("POST", &path, forged).await;
    forged.refused(409, "token_mismatch");
    world.write(&turn).await;
    assert_eq!(world.steps("code", "talks").await, PASSED);

    let path = "/projects/code/pipeline";
    let mut changed = world.site.get(path).await["pipeline"]["definition"].take();
    changed["roles"]["writer"] = json!([headless()]);
    let save = json!({"definition": changed, "expected_revision": 1, "reason": "화면 없는 세션"});
    world.site.done("PUT", path, save).await;
    world.add("code", "hidden", "초안").await;
    assert_eq!(world.steps("code", "hidden").await, PASSED);
    assert!(world.quiet());
    let lane = world.called("lane-hidden", 1).await;
    let given = &lane[0]["assignment"];
    assert_eq!(
        (&lane[0]["mode"], &given["model"], &given["effort"]),
        (&json!("run"), &json!("claude-opus-5-6"), &json!("max"))
    );
    let env = lane[0]["env"].as_array().unwrap();
    assert!(env.contains(&json!("USER")) && env.contains(&json!("LOGNAME")));
    let inherited = lane[0]["env"].as_array().unwrap().iter();
    let mut ours = inherited.filter(|name| name.as_str().unwrap().starts_with("AGENTDESK"));
    assert_eq!(ours.next(), None);
    world.close(server).await;
}

#[tokio::test]
async fn each_provider_starts_in_its_own_channel_even_after_a_refused_start_pg() {
    let mut world = World::open().await;
    let channels = json!({"codex": "4343", "antigravity": "4444"});
    world.channels(channels).await;
    let server = world.serve(SOON);
    world.deleted.store(5001, Ordering::SeqCst);
    for (provider, parent, thread) in [
        ("claude", 4242, 5000),
        ("codex", 4343, 5002),
        ("antigravity", 4444, 5003),
    ] {
        let writer = json!({"agent": "lab-agent", "provider": provider});
        world.project(provider, writer).await;
        world.busy.store(true, Ordering::SeqCst);
        world.add(provider, provider, "초안").await;
        let turn = world.turn().await;
        assert_eq!((&*turn.provider, turn.parent), (provider, parent));
        assert_eq!(turn.channel, thread);
        assert!(!world.busy.load(Ordering::SeqCst));
        let started = |run: &Value| run["state"] == "started";
        let run = world.until(&turn.run(), "run", started).await;
        let left = ["error", "error_at"].map(|by| &run["evidence"][by]);
        assert_eq!(left, [&Value::Null; 2]);
        world.write(&turn).await;
        assert_eq!(world.steps(provider, provider).await, PASSED);
    }
    world.close(server).await;
}

#[tokio::test]
async fn a_turn_that_cannot_start_follows_changes_and_fails_after_ten_minutes_pg() {
    const LATE: &str = "UPDATE stage_runs SET evidence = evidence
         || jsonb_build_object('error_at', NOW() - INTERVAL '11 minutes') WHERE id = $1";
    let world = World::open().await;
    world.channels(json!({"codex": "4040"})).await;
    let server = world.serve(SOON);
    let writer = json!({"agent": "lab-agent", "provider": "codex"});
    world.project("code", writer).await;
    let refused = async |id: &str| {
        let item = world.status("code", id, "running").await;
        let last = |runs: &Value| {
            let mut runs = runs.as_array().unwrap().iter();
            let last = runs.find(|run| run["item_uid"] == item["uid"]);
            last.is_some_and(|run| {
                run["outcome"].is_null() && run["evidence"]["error"] == "Missing Permissions"
            })
        };
        world.until("/project-runs", "runs", last).await;
        world.runs(&item).await.pop().unwrap()
    };
    let ended = async |run: &Value, outcome: &str| {
        let path = format!("/project-runs/{}", run["id"].as_str().unwrap());
        let ended = |run: &Value| run["outcome"] == outcome;
        world.until(&path, "run", ended).await;
    };
    for id in ["first", "then"] {
        world.add("code", id, "초안").await;
    }
    let (first, then) = (refused("first").await, refused("then").await);

    let path = "/projects/code/items/then";
    let revision = world.site.get(path).await["item"]["revision"].take();
    let after = json!({"expected_revision": revision, "depends_on": ["first"]});
    world.site.done("PATCH", path, after).await;
    ended(&then, "cancelled").await;

    let stop = json!({"mode": "finish", "reason": "점검"});
    world.site.done("POST", "/projects/code/stop", stop).await;
    let stopped = |project: &Value| project["control"] == "stopped";
    world.until("/projects/code", "project", stopped).await;
    ended(&first, "cancelled").await;

    let resume = json!({"reason": "끝"});
    world
        .site
        .done("POST", "/projects/code/resume", resume)
        .await;
    let again = refused("first").await;
    assert_ne!(again["id"], first["id"]);
    world.sql(LATE, &again).await;
    ended(&again, "errored").await;
    world.close(server).await;
}

#[tokio::test]
async fn a_stage_handed_over_before_its_turn_begins_is_left_to_the_new_owner_pg() {
    let mut world = World::open().await;
    world.held.send_replace(true);
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    world.add("code", "fix", "초안").await;
    let ready = |runs: &Value| {
        let run = &runs[0];
        run["state"] == "consumed" && !run["evidence"]["thread_id"].is_null()
    };
    let run = world.until("/project-runs", "runs", ready).await[0].take();
    let owner = "/projects/code/stages/make/owner";
    let own = |to: &str| json!({"owner": to, "reason": "이관"});
    world.site.done("PUT", owner, own("coord")).await;
    world.held.send_replace(false);
    let path = format!("/project-runs/{}", run["id"].as_str().unwrap());
    let ended = |run: &Value| run["outcome"] == "cancelled";
    world.until(&path, "run", ended).await;
    assert!(world.quiet());

    world.site.done("PUT", owner, own("server")).await;
    let turn = world.turn().await;
    assert_ne!(turn.run(), path);
    world.write(&turn).await;
    let steps = world.steps("code", "fix").await;
    assert_eq!(steps, [&["make cancelled"][..], &PASSED].concat());
    world.close(server).await;
}

#[tokio::test]
async fn an_item_cancelled_before_its_turn_begins_starts_no_turn_pg() {
    let mut world = World::open().await;
    world.held.send_replace(true);
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    world.add("code", "fix", "초안").await;
    let ready = |runs: &Value| {
        let run = &runs[0];
        run["state"] == "consumed" && !run["evidence"]["thread_id"].is_null()
    };
    world.until("/project-runs", "runs", ready).await;
    let cancel = json!({"action": "cancel", "reason": "취소"});
    let path = "/projects/code/items/fix/actions";
    world.site.done("POST", path, cancel).await;
    world.held.send_replace(false);
    let ended = |runs: &Value| runs[0]["outcome"] == "cancelled";
    world.until("/project-runs", "runs", ended).await;
    assert!(world.quiet());
    world.close(server).await;
}

#[tokio::test]
async fn a_global_stop_plans_no_run_and_calls_no_tool_until_resume_pg() {
    let world = World::open().await;
    let pool = world.site.pool.clone();
    let config = crate::config::snapshot().unwrap();
    let engine = Engine {
        close_decision: crate::services::discord::decisions::project::conclude,
        pool: pool.clone(),
        node: world.node.to_owned(),
        bots: Some(world.bots()),
    };
    let runner = world.runner();
    world.project("code", headless()).await;
    world.add("code", "fix", "초안").await;
    let planned = async || world.site.get("/project-runs").await["runs"].take();

    global_stop::stop(&pool, None).await.unwrap();
    engine.tick(&config).await.unwrap();
    assert_eq!(planned().await, json!([]));
    global_stop::resume(&pool).await.unwrap();
    engine.tick(&config).await.unwrap();
    assert_eq!(planned().await.as_array().map(Vec::len), Some(1));

    global_stop::stop(&pool, None).await.unwrap();
    let (_, calls) = runner.round(&config).await.unwrap();
    assert!(calls.is_empty());
    global_stop::resume(&pool).await.unwrap();
    let server = world.serve(FALLBACK);
    assert_eq!(world.steps("code", "fix").await, PASSED);
    world.called("lane-fix", 1).await;
    world.close(server).await;
}

#[tokio::test]
async fn a_cancelled_project_turn_is_asked_once_for_its_result_and_only_after_resume_pg() {
    let mut world = World::open().await;
    let server = world.serve(SOON);
    world.project("code", thread()).await;
    for (id, stopped) in [("quota", false), ("stopped", true)] {
        world.add("code", id, "초안").await;
        let turn = world.turn().await;
        let started = |run: &Value| run["state"] == "started";
        world.until(&turn.run(), "run", started).await;
        if stopped {
            global_stop::stop(&world.site.pool, None).await.unwrap();
        }
        world
            .finish_turn(&turn, crate::db::turns::TerminalOutcome::Cancelled)
            .await;
        if stopped {
            assert!(world.quiet());
            global_stop::resume(&world.site.pool).await.unwrap();
        }
        let decided = |run: &Value| run["outcome"].is_string() || run["evidence"]["asked"] == true;
        let run = world.until(&turn.run(), "run", decided).await;
        assert!(run["outcome"].is_null(), "{run}");
        let asked = world.turn().await;
        assert_eq!(asked.channel, turn.channel);
        assert_ne!(asked.origin, turn.origin);
        assert!(asked.prompt.starts_with("결과를 받지 못했습니다"));
        world.write(&asked).await;
        assert_eq!(world.steps("code", id).await, PASSED);
        assert!(world.quiet());
    }
    world.close(server).await;
}

#[tokio::test]
async fn a_restart_never_starts_the_same_run_twice_pg() {
    let mut world = World::open().await;
    world.flag("land-fix.hold");
    world.project("code", thread()).await;
    world.add("code", "fix", "초안").await;

    world.stalled = watch::Sender::new(true);
    let killed = world.serve(FALLBACK);
    let handed = world.turn().await;
    drop(killed);
    world.stalled = watch::Sender::new(false);
    let killed = world.serve(FALLBACK);
    let turn = world.turn().await;
    assert_eq!(
        (&turn.origin, turn.channel),
        (&handed.origin, handed.channel)
    );
    let started = |run: &Value| run["state"] == "started";
    world.until(&turn.run(), "run", started).await;
    drop(killed);

    let killed = world.serve(SOON);
    world.pass("code", "first-probe").await;
    world.write(&turn).await;
    world.called("land-fix", 1).await;
    drop(killed);

    let server = world.serve(SOON);
    world.pass("code", "second-probe").await;
    world.called("land-fix", 1).await;
    world.lift("land-fix.hold");
    assert_eq!(world.steps("code", "fix").await, PASSED);
    let calls = world.called("land-fix", 2).await;
    let resumed: Vec<_> = calls.iter().map(|by| &by["runs"][0]["resume"]).collect();
    assert_eq!(resumed, [false, true]);
    world.close(server).await;
}

fn code_agent(mut candidate: Value) -> Value {
    candidate.as_object_mut().unwrap().remove("lane");
    candidate["agent"] = json!("lab-agent");
    candidate
}

#[tokio::test]
async fn ready_item_starts_implementation_within_600_seconds_pg() {
    let mut world = World::open().await;
    let _repo = world.repository();
    world
        .shaped("code", thread(), |body| {
            world::commits(body);
            let stages = &mut body["pipeline"]["stages"];
            stages[0]["needs"] = json!(["design"]);
            let design = json!({"id":"design","name":"설계","optional":true,
                "run":{"agent":"writer","brief":"설계한다"},"outputs":{"doc":"data"}});
            stages.as_array_mut().unwrap().insert(0, design);
        })
        .await;
    let server = world.serve(FALLBACK);
    let item = json!({"id":"fix","title":"수리","priority":"1","skip":["design"],
        "acceptance":[{"id":"done","text":"고친다"}]});
    world.site.done("POST", "/projects/code/items", item).await;
    let turn = world.turn().await;
    assert!(turn.session.is_some());
    let run = world
        .until(&turn.run(), "run", |r| r["state"] == "started")
        .await;
    assert_eq!(run["stage_id"], "make");
    let events =
        crate::db::projects::events::list(&world.site.pool, "code", Some("item_status"), 0)
            .await
            .unwrap();
    let ready = events
        .iter()
        .find(|event| {
            json!(event.item_uid) == run["item_uid"] && event.payload["status"] == "ready"
        })
        .unwrap();
    let started: DateTime<Utc> = run["started_at"].as_str().unwrap().parse().unwrap();
    let elapsed = started - ready.created_at;
    assert!(
        (chrono::TimeDelta::zero()..=chrono::TimeDelta::seconds(600)).contains(&elapsed),
        "{elapsed}"
    );
    world.close(server).await;
}

#[tokio::test]
async fn commit_threads_resume_once_and_review_the_submitted_tree_pg() {
    use crate::services::maintenance::jobs::worktree_orphan_sweep::{
        fetch_resumable_cwds, sweep_with_owners,
    };
    use world::git;

    let mut world = World::open().await;
    let repo = world.repository();
    world.channels(json!({"codex":"4343"})).await;
    let judged = |body: &mut Value| {
        world::commits(body);
        body["pipeline"]["roles"]["reviewer"] =
            json!([code_agent(codex()), code_agent(headless())]);
        body["pipeline"]["stages"][1] = json!({
            "id": "check", "name": "심사", "judges": "make", "criteria": "acceptance",
            "run": {"agent": "reviewer", "brief": "완료 기준을 확인한다"}});
    };
    world.shaped("code", code_agent(codex()), judged).await;
    let killed = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let first = world.turn().await;
    let started = |run: &Value| run["state"] == "started";
    let run = world.until(&first.run(), "run", started).await;
    assert_eq!(run["evidence"]["thread_id"], first.channel.to_string());
    let item = world.status("code", "fix", "running").await;
    assert_eq!(item["stages"][0]["thread"], first.channel.to_string());
    let writer = first.session.as_ref().unwrap();
    assert_eq!((&*first.provider, first.parent), ("codex", 4343));
    assert_eq!(writer.model.as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(writer.effort.as_deref(), Some("high"));
    let tree = &writer.cwd;
    assert_eq!(
        git(tree, "branch --show-current"),
        world.work(&first).await["item"]["branch"].as_str().unwrap()
    );
    drop(killed);
    let answer = crate::db::projects::runs::thread_session(
        &world.site.pool,
        (first.channel, first.parent),
        ("lab-agent", &first.provider),
    )
    .await;
    assert!(matches!(answer, Ok(Some(session)) if &session.cwd == tree));
    let server = world.serve(SOON);
    world.report(&first, pending(Value::Null)).await;
    world.leave(&first).await;
    let again = world.turn().await;
    assert_eq!(again.channel, first.channel);
    assert_eq!(again.origin, format!("{}:1", first.origin));
    assert_eq!(&again.session.as_ref().unwrap().cwd, tree);
    assert!(world.quiet());
    let mut turn = again;
    let report_on = async |world: &World,
                           turn: &world::Turn,
                           report: Value,
                           host: &str,
                           model: &str| {
        world.until(&turn.run(), "run", started).await;
        sqlx::query(
            "INSERT INTO sessions (agent_id, provider, thread_channel_id, instance_id, model, last_heartbeat)
             VALUES ('lab-agent', $1, $2, $3, $4, now())",
        )
        .bind(&turn.provider)
        .bind(turn.channel.to_string())
        .bind(host)
        .bind(turn.session.as_ref().unwrap().model.as_deref().unwrap())
        .execute(&world.site.pool)
        .await
        .unwrap();
        world.report(turn, report).await;
        let shown = world.site.get(&turn.run()).await;
        let evidence = &shown["run"]["evidence"];
        assert_eq!(evidence["session"], json!({"host": host}));
        assert!(evidence["model"].is_null());
        world.record_model(turn, model).await;
        crate::db::projects::runs::name_models(&world.site.pool)
            .await
            .unwrap();
        let updated = world.site.get(&turn.run()).await;
        assert_eq!(updated["run"]["evidence"]["model"], model);
        assert_eq!(updated["run"]["evidence"]["session"]["host"], host);
    };
    let mut previous = None;
    for pass in [false, true] {
        git(tree, "commit --allow-empty -m work");
        let head = git(tree, "rev-parse HEAD");
        let mut report = world::built();
        report["outputs"]["commit"] = json!(head);
        report_on(&world, &turn, report, "mac-book-release", "observed-writer").await;
        let mut review = world.turn().await;
        let judge = review.session.as_ref().unwrap();
        assert_eq!((&*review.provider, review.parent), ("claude", 4242));
        assert_eq!(judge.model.as_deref(), Some("claude-opus-5-6"));
        assert_eq!(judge.effort.as_deref(), Some("max"));
        assert_ne!(review.channel, first.channel);
        assert_ne!(&judge.cwd, tree);
        assert_eq!(git(&judge.cwd, "branch --show-current"), "");
        assert_eq!(git(&judge.cwd, "rev-parse HEAD"), head);
        let kept = fetch_resumable_cwds(&world.site.pool).await.unwrap();
        let root = crate::config::runtime_root().unwrap().join("worktrees");
        let swept = sweep_with_owners(&root, Default::default(), &kept, Some(Default::default()))
            .await
            .unwrap();
        assert_eq!(swept.preserved["database_owner"], 2);
        assert!(std::path::Path::new(tree).is_dir() && std::path::Path::new(&judge.cwd).is_dir());
        if let Some(previous) = previous {
            assert_eq!(review.channel, previous);
        }
        let result =
            json!({"status":"ok","criteria":[{"id":"done","pass":pass,"reason":"검사 결과"}]});
        if !pass {
            let extra = std::path::Path::new(&judge.cwd).join("extra");
            std::fs::write(&extra, "edit").unwrap();
            let path = world.file("report.json", &result.to_string());
            let line = review.told("run submit").replace("<JSON 파일>", &path);
            assert_eq!(world.cli(&line).await.0, 409);
            git(&judge.cwd, "add extra");
            std::fs::write(extra.with_extension("json"), "left").unwrap();
            let stop = json!({"mode":"immediate","reason":"심사 중단"});
            world.site.done("POST", "/projects/code/stop", stop).await;
            world.leave(&review).await;
            let stopped = |project: &Value| project["control"] == "stopped";
            world.until("/projects/code", "project", stopped).await;
            let resume = json!({"reason":"다시 심사"});
            world
                .site
                .done("POST", "/projects/code/resume", resume)
                .await;
            let next = world.turn().await;
            assert_eq!(next.channel, review.channel);
            let retried = &next.session.as_ref().unwrap().cwd;
            assert_eq!(git(retried, "rev-parse HEAD"), head);
            assert_eq!(git(retried, "status --porcelain"), "");
            review = next;
        }
        report_on(
            &world,
            &review,
            result,
            "mac-mini-release",
            "observed-judge",
        )
        .await;
        if !pass {
            previous = Some(review.channel);
            turn = world.turn().await;
            assert_eq!(turn.channel, first.channel);
            assert_eq!(&turn.session.as_ref().unwrap().cwd, tree);
        }
    }
    world.status("code", "fix", "done").await;
    assert!(
        !fetch_resumable_cwds(&world.site.pool)
            .await
            .unwrap()
            .contains(tree)
    );
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn a_commit_cannot_be_reviewed_by_another_agent_of_its_provider_pg() {
    let mut world = World::open().await;
    let repo = world.repository();
    let judged = |body: &mut Value| {
        world::commits(body);
        body["pipeline"]["roles"]["reviewer"] = json!([{"agent":"loose","provider":"claude"}]);
        body["pipeline"]["stages"][1] = json!({
            "id":"check","name":"심사","judges":"make","criteria":"acceptance",
            "run":{"agent":"reviewer","brief":"검사한다"}});
    };
    world.shaped("code", thread(), judged).await;
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    let mut report = world::built();
    report["outputs"]["commit"] = json!(world::git(
        &turn.session.as_ref().unwrap().cwd,
        "rev-parse HEAD"
    ));
    world.report(&turn, report).await;
    world.waits("code", "fix", "only_makers_left").await;
    assert!(world.quiet());
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn the_reason_a_check_failed_reaches_the_next_attempt_pg() {
    const WHY: &str = "제목이 빠졌습니다";
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    for (project, writer) in [("thread", thread()), ("headless", headless())] {
        world.project(project, writer).await;
        world.add(project, project, "제목").await;
    }
    let first = world.turn().await;
    assert!(reasons(&world.write(&first).await).is_empty());
    let second = world.turn().await;
    assert_ne!(second.origin, first.origin);
    assert_eq!(second.channel, first.channel);
    let work = world.write(&second).await;
    assert_eq!(reasons(&work), [WHY]);
    assert_eq!(
        work["previous"]["outputs"][0]["outputs"]["doc"]["value"]["text"],
        "초안"
    );
    for project in ["thread", "headless"] {
        let steps = world.steps(project, project).await;
        assert_eq!(steps, [MISSED, PASSED].concat());
    }
    let lane = world.called("lane-headless", 2).await;
    let given: Vec<_> = lane.iter().map(|by| reasons(&by["runs"][0])).collect();
    assert_eq!(given, [vec![], vec![WHY]]);
    let earlier = &lane[1]["runs"][0]["previous"];
    assert_eq!(earlier["handle"], json!({"session": "headless"}));
    world.close(server).await;
}

#[tokio::test]
async fn the_third_attempt_still_sees_why_the_first_one_failed_pg() {
    let mut world = World::open().await;
    let server = world.serve(FALLBACK);
    world.project("code", thread()).await;
    world.add("code", "fix", "제목").await;
    for text in ["빈 글", "초안"] {
        let turn = world.turn().await;
        let report = json!({"status": "ok", "outputs": {"doc": {"text": text}}});
        world.report(&turn, report).await;
    }
    let turn = world.turn().await;
    let work = world.write(&turn).await;
    assert_eq!(reasons(&work), ["제목이 빠졌습니다"]);
    let earlier = work["earlier"].as_array().unwrap().iter();
    let earlier: Vec<_> = earlier
        .map(|by| (&by["attempt"], &by["failures"][0]["reasons"][0]))
        .collect();
    let (first, second) = (json!("초안이 빠졌습니다"), json!("제목이 빠졌습니다"));
    assert_eq!(earlier, [(&json!(1), &first), (&json!(2), &second)]);
    world.steps("code", "fix").await;
    world.close(server).await;
}

#[tokio::test]
async fn a_reason_that_comes_late_reaches_the_attempt_already_begun_pg() {
    const WHY: [&str; 2] = ["제목이 빠졌습니다", "버튼이 눌리지 않습니다"];
    const IDS: [&str; 2] = ["thread", "headless"];
    let slow = |source: &mut Value| {
        let tools = &mut source["workspaces"]["lab"]["tools"];
        tools["slow"] = tools["check"].clone();
    };
    let judged_twice = |body: &mut Value| {
        let stages = body["pipeline"]["stages"].as_array_mut().unwrap();
        let mut slow = stages[3].clone();
        (slow["id"], slow["run"]["tool"]) = (json!("slow"), json!("slow"));
        stages.push(slow);
    };
    let mut world = World::with(slow).await;
    let server = world.serve(SOON);
    let failure = json!({"class": "default", "reasons": [WHY[1]]});
    let failed = json!({"status": "ok", "measures": {"score": 0}, "failures": [failure]});
    for (id, writer) in IDS.into_iter().zip([thread(), headless()]) {
        world.flag(&format!("land-{id}.hold"));
        world.flag(&format!("slow-{id}.hold"));
        world.answers(&format!("slow-{id}"), &failed);
        world.shaped(id, writer, judged_twice).await;
        world.add(id, id, "제목").await;
    }
    let first = world.turn().await;
    world.write(&first).await;
    world.called("land-headless", 1).await;
    world.answers("lane-headless", &pending(json!({"session": "headless"})));
    for id in IDS {
        world.lift(&format!("land-{id}.hold"));
    }
    let begun = world.turn().await;
    world.reached("lane-headless", 2).await;
    for id in IDS {
        world.called(&format!("slow-{id}"), 1).await;
        world.lift(&format!("slow-{id}.hold"));
    }
    let late = world.turn().await;
    assert_eq!((late.run(), late.channel), (begun.run(), begun.channel));
    assert!(
        late.prompt.starts_with("늦게 도착한 이유"),
        "{}",
        late.prompt
    );
    let both = |runs: &Value| {
        let runs = runs.as_array().unwrap().iter();
        let failures = runs.filter_map(|run| run["failures"].as_array());
        failures.filter(|by| by.len() == 2).count() == 2
    };
    world.until("/project-runs", "runs", both).await;
    for id in IDS {
        world.lift(&format!("slow-{id}.answer"));
    }
    world.lift("lane-headless.answer");
    assert_eq!(reasons(&world.write(&late).await), WHY);
    for id in IDS {
        let mut steps = world.steps(id, id).await;
        steps.retain(|step| step.starts_with("make"));
        assert_eq!(steps, ["make rejected", "make passed"], "{id}");
    }
    let mut calls = world.calls("lane-headless");
    let asked = calls.pop().unwrap();
    assert!(calls.iter().all(|by| by["mode"] == "run"), "{calls:?}");
    assert_eq!(asked["mode"], "ask");
    let said = asked["say"].as_str().unwrap();
    assert!(said.starts_with("늦게 도착한 이유"), "{said}");
    assert_eq!(reasons(&asked["runs"][0]), WHY);
    world.close(server).await;
}

#[tokio::test]
async fn an_issue_reopened_without_unchecked_criteria_asks_until_one_is_written_pg() {
    let mut world = World::open().await;
    world.project("code", thread()).await;
    let server = world.serve(FALLBACK);
    world.sync("OPEN", "", "").await;
    let turn = world.turn().await;
    world.write(&turn).await;
    assert_eq!(world.steps("code", "issue-7").await, PASSED);
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "done").await;

    world.body = "## DoD\n- [x] 눌린다";
    world.event_at = Some(Utc::now());
    for _ in 0..2 {
        world.sync("OPEN", "ReopenedEvent", "아직 안 됩니다").await;
        let item = world.site.get("/projects/code/items/issue-7").await["item"].take();
        assert_eq!(item["status"], "needs_decision");
        let runs = world.runs(&item).await;
        let open = runs.iter().filter(|run| run["state"] != "settled").count();
        assert_eq!(open, 1);
    }
    assert!(world.quiet());

    let old = sqlx::query(
        "UPDATE stage_runs SET input = replace(input::text, '## 완료 기준', '## DoD')::jsonb WHERE state <> 'settled' AND input->'ask'->>'question' LIKE '%`## 완료 기준`%'",
    );
    assert_eq!(
        old.execute(&world.site.pool).await.unwrap().rows_affected(),
        1
    );
    world.body = "요약\n\n## 왜 하나요\n이유\n\n## 무엇이 달라지나요\n- 저장\n\n## 완료 기준\n- [x] 눌린다\n- [ ] 저장된다";
    world.sync("OPEN", "ReopenedEvent", "아직 안 됩니다").await;
    let turn = world.turn().await;
    let given = world.write(&turn).await;
    let wanted = given["criteria"].as_array().unwrap().iter();
    let wanted: Vec<_> = wanted.map(|by| &by["text"]).collect();
    assert_eq!(wanted, ["저장된다"]);
    world.close(server).await;
}

#[tokio::test]
async fn unchecking_the_same_criterion_resumes_a_reopened_issue_pg() {
    let mut world = World::open().await;
    world.project("code", thread()).await;
    let server = world.serve(FALLBACK);
    world.sync("OPEN", "", "").await;
    let turn = world.turn().await;
    world.write(&turn).await;
    assert_eq!(world.steps("code", "issue-7").await, PASSED);
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "done").await;

    let unchecked = std::mem::replace(&mut world.body, "## DoD\n- [x] 눌린다");
    world.event_at = Some(Utc::now());
    world.sync("OPEN", "ReopenedEvent", "아직 안 됩니다").await;
    world.status("code", "issue-7", "needs_decision").await;

    world.body = unchecked;
    world.sync("OPEN", "ReopenedEvent", "아직 안 됩니다").await;
    world.status("code", "issue-7", "running").await;
    let turn = world.turn().await;
    let given = world.write(&turn).await;
    assert_eq!(given["criteria"][0]["text"], "눌린다");
    world.close(server).await;
}

#[tokio::test]
async fn a_closed_issue_starts_over_when_it_is_opened_again_pg() {
    const WHY: &str = "아직 눌리지 않습니다";
    let mut world = World::open().await;
    world.project("code", thread()).await;
    world.sync("OPEN", "", "").await;
    world.status("code", "issue-7", "ready").await;
    for id in ["half", "mine"] {
        let half = json!({"id": id, "title": "반쪽", "repo": "owner/repo", "issue_number": 7});
        world.site.done("POST", "/projects/code/items", half).await;
    }
    let cancel = json!({"action": "cancel", "reason": "하지 않기로 했다"});
    let mine = "/projects/code/items/mine/actions";
    world.site.done("POST", mine, cancel).await;
    world.closer = json!({"__typename": "PullRequest"});
    let mut released = Vec::new();
    for (closed_as, status) in [
        (Value::Null, "done"),
        (json!("NOT_PLANNED"), "cancelled"),
        (json!("COMPLETED"), "done"),
    ] {
        world.closed_as = closed_as;
        world.sync("CLOSED", "ClosedEvent", "").await;
        for id in ["issue-7", "half"] {
            let item = world.status("code", id, status).await;
            released.push((id, item["released_at"].clone()));
        }
        world.status("code", "mine", "cancelled").await;
    }
    assert!(!released[0].1.is_null());
    assert_eq!(released[..2], released[4..]);
    world.closer = Value::Null;
    let server = world.serve(FALLBACK);
    world.sync("OPEN", "ReopenedEvent", "").await;
    let turn = world.turn().await;
    world.write(&turn).await;
    assert_eq!(world.steps("code", "issue-7").await, PASSED);
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "done").await;
    world.status("code", "half", "done").await;
    assert!(world.quiet());

    world.body = "## DoD\n- [ ] 눌린다\n- [ ] 저장된다";
    let actor = |kind: &str, login: &str| json!({"__typename": kind, "login": login});
    let comment = |association: &str, author: Value, body: &str| json!({"body": body, "authorAssociation": association, "author": author});
    let mut untrusted = [
        ("CONTRIBUTOR", actor("User", "outsider")),
        ("NONE", actor("User", "github-actions")),
        ("NONE", actor("Bot", "other-actions")),
        ("OWNER", Value::Null),
        ("MEMBER", json!({"__typename": "User"})),
        ("COLLABORATOR", actor("Unknown", "unverified")),
        ("UNKNOWN", actor("User", "outsider")),
    ]
    .map(|(association, author)| comment(association, author, "외부 사유"))
    .to_vec();
    untrusted.push(json!({"body": "외부 사유", "author": actor("User", "outsider")}));
    let owner = comment("OWNER", actor("User", "owner"), "이전 사유");
    let member = comment("MEMBER", actor("User", "member"), WHY);
    let crowd = |n| untrusted.iter().cycle().take(n).cloned();
    let mut comments: Vec<_> = crowd(20).collect();
    comments.extend([owner.clone(), member]);
    comments.extend(crowd(39));
    comments.push(comment(
        "OWNER",
        actor("User", "owner"),
        "<!-- adk-progress:start -->\n진행\n<!-- adk-progress:end -->",
    ));
    world.event_at = Some(Utc::now());
    for fault in [
        CommentFault::MissingCursor,
        CommentFault::RepeatedCursor,
        CommentFault::Unreachable,
    ] {
        let pages = world
            .sync_comments("OPEN", "ReopenedEvent", comments.clone(), Some(fault))
            .await;
        assert_eq!(pages, ["comment:42"]);
        let items = world.site.get("/projects/code/items").await;
        assert_eq!(
            items["sources"]["github"]["error"]["reason"],
            "github_unreachable"
        );
        let item = world.site.get("/projects/code/items/issue-7").await;
        assert_eq!(item["item"]["status"], "done");
    }
    let pages = world
        .sync_comments("OPEN", "ReopenedEvent", comments.clone(), None)
        .await;
    let turn = world.turn().await;
    let given = world.write(&turn).await;
    assert_eq!(given["item"]["body"], world.body);
    let wanted = given["criteria"].as_array().unwrap().iter();
    let wanted: Vec<_> = wanted.map(|by| &by["text"]).collect();
    assert_eq!(wanted, ["눌린다", "저장된다"]);
    let expected = format!("GitHub 이슈가 다시 열렸습니다. {WHY}");
    assert_eq!(reasons(&given), [expected.as_str()]);
    assert_eq!(pages, ["comment:42", "comment:22"]);
    let again = world.steps("code", "issue-7").await;
    assert_eq!(again[1..], [&PASSED[1..], &PASSED[..]].concat());
    world
        .sync_comments("OPEN", "ReopenedEvent", comments, None)
        .await;
    assert_eq!(world.steps("code", "issue-7").await, again);
    world.event_at = None;
    let landed = world.called("land-issue-7", 2).await;
    let left = landed
        .iter()
        .map(|by| &by["runs"][0]["item"]["open_siblings"]);
    assert_eq!(left.collect::<Vec<_>>(), [1, 1]);
    let mut stale = owner.clone();
    stale["createdAt"] = json!(Utc::now() - chrono::Duration::minutes(2));
    let bot = comment("NONE", actor("Bot", "github-actions"), "자동 검사");
    let collaborator = comment("COLLABORATOR", actor("User", "collaborator"), "협업 사유");
    let blank = comment("MEMBER", actor("User", "member"), "  ");
    for (round, (candidates, crowd, reason)) in [
        (
            vec![owner.clone()],
            6,
            "GitHub 이슈가 다시 열렸습니다. 이전 사유",
        ),
        (
            vec![collaborator],
            6,
            "GitHub 이슈가 다시 열렸습니다. 협업 사유",
        ),
        (vec![bot], 6, "GitHub 이슈가 다시 열렸습니다. 자동 검사"),
        (vec![stale.clone()], 6, "GitHub 이슈가 다시 열렸습니다."),
        (
            vec![owner.clone()],
            20,
            "GitHub 이슈가 다시 열렸습니다. 이전 사유",
        ),
        (vec![owner, blank], 20, "GitHub 이슈가 다시 열렸습니다."),
    ]
    .into_iter()
    .enumerate()
    {
        let mut comments = vec![stale.clone(); 20];
        comments.extend(candidates);
        comments.extend(untrusted.iter().cycle().take(crowd).cloned());
        let pages = world
            .sync_comments("OPEN", "ReopenedEvent", comments, None)
            .await;
        assert_eq!(pages.len(), usize::from(crowd == 20));
        let turn = world.turn().await;
        assert_eq!(reasons(&world.work(&turn).await), [reason]);
        world
            .report(
                &turn,
                json!({"status": "ok", "outputs": {
            "doc": {"text": format!("초안 {round} {reason}")}}}),
            )
            .await;
        world.steps("code", "issue-7").await;
    }
    world.close(server).await;
}

#[tokio::test]
async fn manual_repin_delivers_the_new_body_while_another_item_runs_pg() {
    let mut world = World::open().await;
    world.project("code", thread()).await;
    let server = world.serve(SOON);
    world.sync("OPEN", "", "").await;
    let first = world.turn().await;
    assert_eq!(world.write(&first).await["item"]["body"], world.body);
    world.status("code", "issue-7", "done").await;

    world.add("code", "other", "병행 작업").await;
    let other = world.turn().await;
    world
        .until(&other.run(), "run", |run| run["state"] == "started")
        .await;
    let path = "/projects/code/items/issue-7";
    let revision = world.site.get(path).await["item"]["revision"].take();
    let body = "수정된 설계 요청";
    let patch = json!({"expected_revision":revision,"body":body});
    world.site.done("PATCH", path, patch).await;
    world
        .site
        .done(
            "POST",
            &format!("{path}/repin"),
            json!({"reason":"새 본문 반영"}),
        )
        .await;

    let next = world.turn().await;
    let input = world.write(&next).await;
    assert_eq!(input["item"]["id"], "issue-7");
    assert_eq!(input["item"]["body"], body);
    assert_eq!(
        world.site.get(&other.run()).await["run"]["state"],
        "started"
    );
    world.write(&other).await;
    world.close(server).await;
}

#[tokio::test]
async fn reopening_one_issue_does_not_wait_for_another_live_worker_pg() {
    let mut world = World::open().await;
    world.channels(json!({"codex":"4343"})).await;
    world
        .project("code", json!({"agent":"lab-agent","provider":"codex"}))
        .await;
    let server = world.serve(SOON);
    world.sync("OPEN", "", "").await;
    let first = world.turn().await;
    world.write(&first).await;
    assert_eq!(world.steps("code", "issue-7").await, PASSED);
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "done").await;

    world.add("code", "other", "초안").await;
    let other = world.turn().await;
    let before = world
        .until(&other.run(), "run", |run| run["state"] == "started")
        .await;
    world
        .site
        .send(
            "POST",
            "/projects/code/items/other/repin",
            json!({"reason":"manual"}),
        )
        .await
        .refused(409, "project_session_live");

    world.body = "## DoD\n- [x] 눌린다\n- [ ] 저장된다";
    world.event_at = Some(Utc::now());
    world
        .sync("OPEN", "ReopenedEvent", "아직 저장되지 않습니다")
        .await;
    assert!(world.site.get("/projects/code/items").await["sources"]["github"]["error"].is_null());
    let reopened = world.turn().await;
    assert_ne!(reopened.run(), other.run());
    let work = world.write(&reopened).await;
    assert_eq!(work["criteria"][0]["text"], "저장된다");
    let after = world.site.get(&other.run()).await["run"].clone();
    assert_eq!(
        (&after["id"], &after["state"]),
        (&before["id"], &before["state"])
    );
    assert_eq!(after["state"], "started");
    world.write(&other).await;
    assert_eq!(world.steps("code", "other").await, PASSED);
    assert_eq!(world.steps("code", "issue-7").await[4..], PASSED);
    world.close(server).await;
}

#[tokio::test]
async fn an_issue_reopened_before_the_last_run_settles_starts_over_once_pg() {
    let mut world = World::open().await;
    world.project("code", thread()).await;
    let server = world.serve(SOON);
    world.sync("OPEN", "", "").await;
    let first = world.turn().await;
    world.write(&first).await;
    assert_eq!(world.steps("code", "issue-7").await, PASSED);
    let item = world.status("code", "issue-7", "done").await;
    let last = world.runs(&item).await.pop().unwrap();
    let time = |name: &str| last[name].as_str().unwrap().parse::<DateTime<Utc>>();
    let (reserved, settled) = (time("reserved_at").unwrap(), time("settled_at").unwrap());
    world.event_at = Some(reserved + (settled - reserved) / 2);
    for _ in 0..2 {
        world
            .sync("OPEN", "ReopenedEvent", "아직 저장되지 않습니다")
            .await;
    }
    let again = world.turn().await;
    world.write(&again).await;
    let steps = world.steps("code", "issue-7").await;
    assert_eq!(steps[4..], PASSED);
    world
        .sync("OPEN", "ReopenedEvent", "아직 저장되지 않습니다")
        .await;
    assert_eq!(world.steps("code", "issue-7").await, steps);
    world.close(server).await;
}

#[tokio::test]
async fn an_issue_closed_by_a_merge_or_by_its_own_tool_cancels_nothing_pg() {
    let mut world = World::open().await;
    world.flag("land-issue-7.hold");
    world.answers("land-issue-7", &pending(json!({"deploy": 7})));
    world.project("code", thread()).await;
    world.sync("OPEN", "", "").await;
    let server = world.serve(FALLBACK);
    let turn = world.turn().await;
    world.closer = json!({"__typename": "PullRequest"});
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "running").await;
    world.write(&turn).await;
    world.called("land-issue-7", 1).await;
    world.closer = Value::Null;
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.lift("land-issue-7.hold");
    let rests = |runs: &Value| !runs[0]["check_after"].is_null();
    world.until("/project-runs?stage=land", "runs", rests).await;
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.lift("land-issue-7.answer");
    assert_eq!(world.steps("code", "issue-7").await, PASSED);
    world.close(server).await;
}

#[tokio::test]
async fn an_issue_closed_during_a_tool_is_cancelled_by_the_next_sync_after_it_ends_pg() {
    let mut world = World::open().await;
    for tool in ["check", "land"] {
        world.flag(&format!("{tool}-issue-7.hold"));
    }
    world.project("code", headless()).await;
    world.sync("OPEN", "", "").await;
    let server = world.serve(SOON);
    world.called("check-issue-7", 1).await;
    world.event_at = Some(Utc::now());
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "running").await;
    world.lift("check-issue-7.hold");
    world.called("land-issue-7", 1).await;
    world.sync("CLOSED", "ClosedEvent", "").await;
    let ended = |runs: &Value| runs[0]["outcome"] == "cancelled";
    world.until("/project-runs?stage=land", "runs", ended).await;
    let steps = world.steps("code", "issue-7").await;
    assert_eq!(steps, ["make passed", "check passed", "land cancelled"]);
    let item = world.status("code", "issue-7", "done").await;
    let stages = item["stages"].as_array().unwrap().iter();
    let shown = stages.map(|by| json!([by["state"], by["attempt"], by["started"]]));
    let left = [json!(["cancelled", 0, true]), json!(["waiting", 0, false])];
    assert_eq!(shown.skip(2).collect::<Vec<_>>(), left);
    world.close(server).await;
}

#[tokio::test]
async fn a_moved_item_takes_its_issue_to_the_new_parent_pg() {
    let mut world = World::open().await;
    for id in ["code", "tools"] {
        world.project(id, headless()).await;
    }
    let bare = |body: &mut Value| {
        body["project"]["repo"] = Value::Null;
        body["project"]["umbrella_issue"] = Value::Null;
    };
    world.shaped("alone", headless(), bare).await;
    assert!(world.sync("OPEN", "", "").await.is_empty());
    for (from, to, parent, changed) in [
        ("code", "tools", 4, Some("addSubIssue I5 I7")),
        ("tools", "alone", 5, Some("removeSubIssue I5 I7")),
        ("alone", "code", 9, Some("addSubIssue I4 I7")),
        ("code", "alone", 9, None),
    ] {
        let path = format!("/projects/{from}/items/issue-7");
        let revision = world.site.get(&path).await["item"]["revision"].take();
        let to = json!({"to_project": to, "expected_revision": revision, "reason": "옮긴다"});
        world.site.done("POST", &format!("{path}/move"), to).await;
        world.parent = None;
        assert!(world.sync("OPEN", "", "").await.is_empty());
        world.parent = Some(parent);
        let changed = Vec::from_iter(changed);
        assert_eq!(world.sync("OPEN", "", "").await, changed, "{from}");
        assert!(world.sync("OPEN", "", "").await.is_empty());
    }
    world.site.close().await;
}

#[tokio::test]
async fn an_issue_github_does_not_know_holds_back_no_other_pg() {
    let world = World::open().await;
    for id in ["a", "code"] {
        world.project(id, headless()).await;
    }
    let lost = json!({"id": "lost", "title": "남는 일", "repo": "owner/repo", "issue_number": 8});
    world.site.done("POST", "/projects/code/items", lost).await;
    let to = json!({"to_project": "a", "expected_revision": 1, "reason": "옮긴다"});
    let path = "/projects/code/items/lost/move";
    world.site.done("POST", path, to).await;
    assert!(world.sync("OPEN", "", "").await.is_empty());
    world.status("code", "issue-7", "ready").await;
    world.site.close().await;
}

#[tokio::test]
async fn a_lane_session_is_followed_until_it_reports_pg() {
    let world = World::open().await;
    let server = world.serve(SOON);
    world.answers("lane-first", &pending(json!({"session": "first"})));
    world.project("code", headless()).await;
    world.add("code", "first", "초안").await;
    let calls = world.reached("lane-first", 2).await;
    let handles: Vec<_> = calls[..2]
        .iter()
        .map(|by| &by["runs"][0]["handle"])
        .collect();
    assert_eq!(handles, [&Value::Null, &json!({"session": "first"})]);
    drop(server);
    let server = world.serve(SOON);
    world.add("code", "second", "초안").await;
    world.waits("code", "second", "lane_full").await;
    world.lift("lane-first.answer");
    for id in ["first", "second"] {
        assert_eq!(world.steps("code", id).await, PASSED);
    }
    world.close(server).await;
}

async fn registered_lane(plan: Value) -> (World, super::world::Server) {
    let world = registered_lanes(|_| ()).await;
    world.project("code", headless()).await;
    world.file("host-plan", &plan.to_string());
    let server = world.serve(SOON);
    (world, server)
}

async fn cancel_lane(world: &World, item: &str) {
    world
        .site
        .done(
            "POST",
            &format!("/projects/code/items/{item}/actions"),
            json!({"action": "cancel", "reason": "시험 종료"}),
        )
        .await;
}

const PIPELINE: &str = "/projects/code/pipeline";
const NEW_BRIEF: &str = "새 초안을 만든다";

async fn revise_brief(world: &World) -> Reply {
    let mut pipeline = world.site.get(PIPELINE).await["pipeline"].take();
    pipeline["definition"]["stages"][0]["run"]["brief"] = json!(NEW_BRIEF);
    let save = json!({
        "definition": pipeline["definition"], "expected_revision": pipeline["revision"],
        "reason": "새 지시"
    });
    world.site.send("PUT", PIPELINE, save).await
}

async fn resume_after_edit(world: &World, item: &str) {
    let site = &world.site;
    let stop = json!({"mode":"finish","reason":"개정"});
    let stopped = site.done("POST", "/projects/code/stop", stop).await;
    assert_eq!(stopped["project"]["control"], "stopped");
    let resume = |rev: &Value| json!({"reason":"계속","expected_pipeline_revision":rev});
    let stale = resume(&stopped["project"]["pipeline_revision"]);
    let saved = revise_brief(world).await;
    assert_eq!(saved.status, StatusCode::OK);
    let path = "/projects/code/resume";
    site.send("POST", path, stale)
        .await
        .refused(409, "pipeline_revision_conflict");
    tick_engine(world, None).tick(&site.config).await.unwrap();
    assert_eq!(
        site.get("/projects/code").await["project"]["control"],
        "stopped"
    );
    assert!(item_runs(world, "code", item).await.is_empty());
    site.done("POST", path, resume(&saved.json()["revision"]))
        .await;
}

async fn return_old_landing(world: &World, item: &str, text: &str) {
    let site = &world.site;
    let ready = |next: &Value| next[0]["stage_id"] == "land";
    world
        .until("/projects/code/next?owner=coord", "next", ready)
        .await;
    let path = format!("/projects/code/items/{item}");
    let old = site
        .done("POST", &format!("{path}/runs"), json!({"stage":"land"}))
        .await;
    let id = old["run"]["id"].as_str().unwrap();
    let report = json!({"status":"ok","outputs":{"doc":{"text":text}}});
    world.file("host-plan", &json!({"report":report}).to_string());
    let redo = json!({"action":"redo","stage":"make","reason":"새 글"});
    site.done("POST", &format!("{path}/actions"), redo).await;
    let next = actual_lane_maker(world, "code", item, 1).await;
    actual_lane_finished(world, &next, |r| r["outcome"] == "passed").await;
    world
        .until("/projects/code/next?owner=coord", "next", ready)
        .await;
    let late = json!({"report":{"status":"ok","outputs":{"main":{"text":"옛 글"}}}});
    let reply = site
        .done("POST", &format!("/project-runs/{id}/result"), late)
        .await;
    assert_eq!(reply["accepted"], false);
    assert_eq!(reply["run"]["outcome"], "superseded");
    let owner = json!({"owner":"server","reason":"새 글 착지"});
    site.done("PUT", "/projects/code/stages/land/owner", owner)
        .await;
}

async fn check_effects(world: &World, item: &str, before: usize, actions: &[&str], text: &str) {
    let runs = item_runs(world, "code", item).await;
    let made: Vec<_> = runs.iter().filter(|r| r["stage_id"] == "make").collect();
    assert_eq!(made.len(), actions.len(), "{item}");
    let calls = world.called("lane-host", before + actions.len()).await;
    let session = calls[before]["args"]["--session"].as_str().unwrap();
    let changes = events::list(&world.site.pool, "code", Some("run_changed"), 0)
        .await
        .unwrap();
    for (i, run) in made.iter().enumerate() {
        let call = &calls[before + i];
        assert_eq!(call["action"], actions[i]);
        assert_eq!(call["args"]["--session"], session);
        assert_eq!(run["handle"]["session"], session);
        assert_eq!(run["handle"]["run_id"], run["id"]);
        assert_eq!(run["owner"], "server");
        assert_eq!(run["node_id"], world.node);
        assert_eq!(call["input"]["run"]["run_id"], run["id"]);
        let id = run["id"].as_str().unwrap().parse().unwrap();
        let settled = changes.iter().filter(|e| {
            e.run_id == Some(id)
                && e.payload["state"] == "settled"
                && e.payload["was"][0] != "settled"
        });
        assert_eq!(settled.count(), 1, "{item}");
    }
    let landed = world.called(&format!("land-{item}"), 1).await;
    assert_eq!(
        landed[0]["runs"][0]["inputs"]["make"]["doc"]["value"]["text"], text,
        "{item}"
    );
    assert_eq!(
        runs.iter()
            .filter(|r| r["stage_id"] == "land" && r["outcome"] == "passed")
            .count(),
        1,
        "{item}"
    );
}

#[tokio::test]
async fn a_registered_session_lands_once_across_dispatch_and_revision_faults_pg() {
    let world = registered_lanes(|_| ()).await;
    let lane = world.tools.path().join("lane_run.sh");
    std::fs::copy(&lane, world.tools.path().join("dispatch.sh")).unwrap();
    std::fs::write(
        lane,
        r#"#!/bin/sh
dir=$(dirname "$0")
if [ -f "$dir/lose-reply" ]; then exec >/dev/null; fi
exec "$dir/dispatch.sh" "$@"
"#,
    )
    .unwrap();
    world.project("code", headless()).await;
    let once = &["start"][..];
    for (item, actions, text) in [
        ("reserved", once, "초안"),
        ("lost", once, "초안"),
        ("offline", once, "초안"),
        ("late", &["start", "resume"][..], "새 초안"),
        ("revised", once, "초안"),
    ] {
        let site = &world.site;
        let before = world.calls("lane-host").len();
        world.file("host-plan", "{}");
        world.flag("host-hold");
        world.add("code", item, "초안").await;
        if item == "revised" {
            resume_after_edit(&world, item).await;
        }
        if item == "late" {
            let owner = json!({"owner":"coord","reason":"착지 보류"});
            site.done("PUT", "/projects/code/stages/land/owner", owner)
                .await;
        }
        tick_engine(&world, None).tick(&site.config).await.unwrap();
        let reserved = item_runs(&world, "code", item).await;
        assert_eq!(reserved.len(), 1, "{item}");
        let initial = &reserved[0];
        assert_eq!(initial["state"], "reserved", "{item}");
        world.called("lane-host", before).await;

        if item == "lost" {
            world.flag("lose-reply");
        }
        let mut server = world.serve(SOON);
        let calls = world.called("lane-host", before + 1).await;
        let start = &calls[before];
        if item == "revised" {
            assert_eq!(start["input"]["assignment"]["brief"], NEW_BRIEF);
        }
        assert_eq!(start["input"]["run"]["run_id"], initial["id"]);
        let id = initial["id"].as_str().unwrap();
        let path = format!("/project-runs/{id}");
        if item == "lost" {
            let unknown = world.until(&path, "run", |r| r["state"] == "unknown").await;
            assert!(unknown["handle"].is_null());
            assert_eq!(unknown["resource_held"], true);
            assert_eq!(unknown["node_id"], world.node);
            assert_eq!(unknown["owner"], "server");
            revise_brief(&world)
                .await
                .refused(409, "project_session_live");
            drop(server);
            world.lift("lose-reply");
            server = world.serve(SOON);
        }
        let started = actual_lane_finished(&world, initial, |r| r["state"] == "started").await;
        assert_eq!(started["handle"]["session"], start["args"]["--session"]);
        let claim = format!("/projects/code/items/{item}/runs");
        site.send("POST", &claim, json!({"stage":"make"}))
            .await
            .refused(409, "stage_owned_by_server");
        let owners = item_runs(&world, "code", item).await;
        assert_eq!(owners.len(), 1, "{item}");
        assert_eq!(owners[0]["owner"], "server");
        if item == "offline" {
            drop(server);
            world.lift("host-hold");
            let exit = world
                .tools
                .path()
                .join(format!("lane-state/{id}/exit.json"));
            let ended = async || std::fs::metadata(&exit).map_err(|e| e.to_string());
            poll_within(ended, WAIT_CAP, "worker exit during restart")
                .await
                .unwrap();
            assert!(site.get(&path).await["run"]["outcome"].is_null());
            server = world.serve(SOON);
        } else {
            world.lift("host-hold");
        }
        actual_lane_finished(&world, initial, |r| r["outcome"] == "passed").await;
        if item == "late" {
            return_old_landing(&world, item, text).await;
        }
        world.status("code", item, "done").await;
        drop(server);
        check_effects(&world, item, before, actions, text).await;
    }
    world.site.close().await;
}

#[tokio::test]
async fn a_registered_lane_without_accounts_starts_no_worker_pg() {
    let (world, server) = registered_lane(json!({})).await;
    world.flag("host-no-accounts");
    world.add("code", "no-accounts", "초안").await;
    let no_accounts = actual_lane_maker(&world, "code", "no-accounts", 0).await;
    actual_lane_finished(&world, &no_accounts, |run| run["outcome"] == "not_started").await;
    assert!(world.calls("lane-host").is_empty());
    cancel_lane(&world, "no-accounts").await;
    world.lift("host-no-accounts");
    world.close(server).await;
}

#[tokio::test]
async fn an_actual_registered_lane_survives_replays_and_preserves_ownership_pg() {
    let (world, mut server) = registered_lane(json!({"quota": ["first"], "report": {
        "status": "ok", "outputs": {"doc": {"text": "빈 글"}},
        "handle": {"host": "forged", "log": ["forged"]}
    }}))
    .await;
    let args = |call: &Value| call["args"].clone();
    world.flag("host-hold");
    world.flag("check-rework.hold");
    world.add("code", "rework", "초안").await;
    let initial = actual_lane_maker(&world, "code", "rework", 0).await;
    let called = world.called("lane-host", 1).await;
    let first = args(&called[0]);
    assert_eq!(called[0]["action"], "start");
    assert_eq!(first["--account"], "first");
    assert_eq!(first["--model"], "claude-opus-5-6");
    assert_eq!(first["--effort"], "max");
    assert_eq!(first["--provider"], "claude");
    let started = actual_lane_finished(&world, &initial, |run| {
        run["state"] == "started" && !run["check_after"].is_null()
    })
    .await;
    let old = started["check_after"].as_str().unwrap();
    let polled = actual_lane_finished(&world, &initial, |run| {
        run["check_after"].as_str().is_some_and(|next| next > old)
    })
    .await;
    world.called("lane-host", 1).await;
    drop(server);
    server = world.serve(SOON);
    let old = polled["check_after"].as_str().unwrap();
    actual_lane_finished(&world, &initial, |run| {
        run["check_after"].as_str().is_some_and(|next| next > old)
    })
    .await;
    world.called("lane-host", 1).await;
    let folder = world
        .tools
        .path()
        .join("lane-state")
        .join(initial["id"].as_str().unwrap());
    let log = folder.join("run.log");
    let mut lines = std::fs::OpenOptions::new().append(true).open(log).unwrap();
    std::io::Write::write_all(&mut lines, b"2026-01-01T00:00:00Z refused turn=1 reason=/private/input account=first\n2026-01-01T00:00:00Z dispatch turn=2 token=hidden\n").unwrap();
    world.lift("host-hold");
    let result = actual_lane_finished(&world, &initial, |run| run["outcome"].is_string()).await;
    assert_eq!(
        result["outputs"][0]["outputs"]["doc"]["value"]["text"],
        "빈 글"
    );
    assert_eq!(result["handle"]["host"], "mac");
    let events: Vec<_> = result["handle"]["log"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap().split_once(' ').unwrap().1)
        .collect();
    assert_eq!(
        events,
        [
            "dispatch turn=1",
            "refused turn=1",
            "exit turn=1 code=75",
            "dispatch turn=2",
            "exit turn=2 code=0"
        ]
    );
    let calls = world.called("lane-host", 2).await;
    assert_eq!(calls[1]["action"], "resume");
    let second = args(&calls[1]);
    assert_eq!(second["--account"], "second");
    for key in ["--session", "--model", "--effort", "--provider"] {
        assert_eq!(second[key], first[key]);
    }
    world.reached("check-rework", 1).await;
    world.file("host-plan", "{}");
    world.lift("check-rework.hold");
    let rework = actual_lane_maker(&world, "code", "rework", 1).await;
    let remade = actual_lane_finished(&world, &rework, |run| run["outcome"].is_string()).await;
    assert_eq!(remade["handle"]["log"].as_array().unwrap().len(), 2);
    assert_eq!(
        world.steps("code", "rework").await,
        [&["make rejected", "check failed"][..], &PASSED].concat()
    );
    let calls = world.called("lane-host", 3).await;
    assert_eq!(calls[2]["action"], "resume");
    assert_eq!(args(&calls[2]), second);
    world.close(server).await;
}

async fn replay_registered_lane_ask(item: &str, plan: Value) {
    let (world, server) = registered_lane(plan).await;
    world.add("code", item, "초안").await;
    let run = actual_lane_maker(&world, "code", item, 0).await;
    let settled = actual_lane_finished(&world, &run, |run| run["outcome"].is_string()).await;
    assert_eq!(world.steps("code", item).await, PASSED);
    let calls = world.called("lane-host", 2).await;
    let start = &calls[0];
    let ask = &calls[1];
    assert_eq!(start["action"], "start");
    assert_eq!(ask["action"], "ask");
    assert_eq!(start["args"], ask["args"]);
    let mut replay = ask["input"].clone();
    let entry = replay["run"].take();
    replay["runs"] = json!([entry]);
    replay["mode"] = json!("ask");
    replay["ask_id"] = settled["evidence"]["ask_id"].clone();
    replay["accounts"] = json!({"running": null, "blocked": null});
    let mut child = std::process::Command::new(world.tools.path().join("lane_run.sh"))
        .args([
            "mac",
            world.tools.path().join("worker.py").to_str().unwrap(),
            world.tools.path().join("lane-state").to_str().unwrap(),
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        &mut child.stdin.take().unwrap(),
        replay.to_string().as_bytes(),
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    let result = &result["results"][settled["id"].as_str().unwrap()];
    assert_eq!(result["status"], "ok");
    assert_eq!(result["ask_id"], settled["evidence"]["ask_id"]);
    world.called("lane-host", 2).await;
    world.close(server).await;
}

#[tokio::test]
async fn a_registered_lane_replays_the_ask_for_missing_report_pg() {
    replay_registered_lane_ask("missing", json!({"omit": true})).await;
}

#[tokio::test]
async fn a_registered_lane_replays_the_ask_for_invalid_outputs_pg() {
    replay_registered_lane_ask("invalid", json!({"invalid": true})).await;
}

#[tokio::test]
async fn a_registered_lane_replays_the_ask_for_nonfinite_json_pg() {
    replay_registered_lane_ask("nonfinite", json!({"nonfinite": true})).await;
}

#[tokio::test]
async fn a_deferred_lane_result_with_a_bad_risk_tier_is_asked_to_fix_it_once_pg() {
    let (world, server) = registered_lane(json!({"report": {
        "status": "pending", "check_after_s": 3600, "reason": "CI 대기", "risk_tier": "medium",
    }}))
    .await;
    world.add("code", "bad-tier", "초안").await;
    let run = actual_lane_maker(&world, "code", "bad-tier", 0).await;
    actual_lane_finished(&world, &run, |_| world.calls("lane-host").len() > 1).await;
    let ask = &world.calls("lane-host")[1];
    assert_eq!(ask["action"], "ask");
    assert!(ask["input"]["say"].as_str().unwrap().contains("risk_tier"));
    let ended = actual_lane_finished(&world, &run, |run| run["outcome"].is_string()).await;
    assert_eq!(ended["outcome"], "errored");
    assert!(
        ended["handle"]["log"][3]
            .as_str()
            .unwrap()
            .ends_with("exit turn=2 code=0")
    );
    cancel_lane(&world, "bad-tier").await;
    world.close(server).await;
}

#[tokio::test]
async fn a_registered_lane_whose_session_vanishes_is_asked_again_not_ended_pg() {
    let (world, server) = registered_lane(json!({})).await;
    world.flag("host-hold");
    world.add("code", "orphan", "초안").await;
    let orphan = actual_lane_maker(&world, "code", "orphan", 0).await;
    let held = actual_lane_finished(&world, &orphan, |run| {
        run["state"] == "started" && !run["check_after"].is_null()
    })
    .await;
    let calls = world.called("lane-host", 1).await;
    let child = &calls[0];
    actual_lane_kill(child, "parent");
    let old = held["check_after"].as_str().unwrap();
    actual_lane_finished(&world, &orphan, |run| {
        run["state"] == "started" && run["check_after"].as_str().is_some_and(|next| next > old)
    })
    .await;
    world.called("lane-host", 1).await;
    actual_lane_kill(child, "pid");
    world.lift("host-hold");
    actual_lane_finished(&world, &orphan, |run| run["outcome"].is_string()).await;
    assert_eq!(world.steps("code", "orphan").await, PASSED);
    let calls = world.called("lane-host", 2).await;
    assert_eq!(calls[1]["action"], "ask");
    assert_eq!(calls[1]["args"]["--session"], child["args"]["--session"]);
    world.close(server).await;
}

#[tokio::test]
async fn a_review_whose_target_changed_meanwhile_is_done_again_by_any_model_pg() {
    let world = registered_lanes(|_| ()).await;
    lane_contract(&world, "review-target-contract", "10\n");
    world.site.close().await;
}

#[tokio::test]
async fn a_lane_out_of_every_account_hands_its_work_to_another_model_pg() {
    let world = registered_lanes(also_codex).await;
    let both = |body: &mut Value| {
        body["pipeline"]["roles"]["writer"] = json!([headless(), codex()]);
    };
    world.shaped("code", headless(), both).await;
    let plan = json!({"quota": ["first", "second"]});
    world.file("host-plan", &plan.to_string());
    let server = world.serve(SOON);
    world.add("code", "limited", "초안").await;
    let limited = actual_lane_maker(&world, "code", "limited", 0).await;
    let limited = actual_lane_finished(&world, &limited, |run| run["outcome"].is_string()).await;
    assert_eq!(limited["outcome"], "not_started");
    let next = actual_lane_maker(&world, "code", "limited", 1).await;
    actual_lane_finished(&world, &next, |run| run["outcome"].is_string()).await;
    let calls = world.called("lane-host", 3).await;
    let ran = calls
        .iter()
        .map(|by| by["args"]["--account"].as_str().unwrap());
    assert_eq!(ran.collect::<Vec<_>>(), ["first", "second", "codex"]);
    assert_eq!(calls[2]["action"], "start");
    world.status("code", "limited", "done").await;
    world.close(server).await;
}

async fn codex_used(world: &World, buckets: Value) {
    let used = "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
                VALUES ('codex', 'default', $1, EXTRACT(EPOCH FROM NOW())::BIGINT)
                ON CONFLICT (provider, profile_id) DO UPDATE SET data = EXCLUDED.data";
    let used = sqlx::query(used).bind(json!({"buckets": buckets}).to_string());
    used.execute(&world.site.pool).await.unwrap();
    refresh_provider_pressure_from_db(&world.site.pool).await;
}

fn thread_writers(body: &mut Value) {
    world::commits(body);
    body["pipeline"]["roles"]["writer"] = json!([code_agent(codex()), code_agent(headless())]);
}

#[tokio::test]
async fn thread_handoff_waits_for_all_channel_accounts_and_then_for_reset_pg() {
    use crate::config::TestEnvVarGuard;
    use crate::db::turns::TerminalOutcome;
    use crate::services::discord::runtime_store::org_schema_path;

    let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut world = World::with_lock(lock, |_| ()).await;
    let repo = world.repository();
    let home = world.tools.path().canonicalize().unwrap();
    let home_guard = TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
    let backup = home.join(".adk/profiles/codex/backup");
    std::fs::create_dir_all(&backup).unwrap();
    let org = org_schema_path().unwrap();
    std::fs::create_dir_all(org.parent().unwrap()).unwrap();
    let schema = json!({
        "version":1,"agents":{"lab-agent":{"display_name":"Lab","provider":"codex"}},
        "channels":{"by_id":{"4343":{"agent":"lab-agent"}}},
        "provider_auth_profiles":{"backup":{"provider":"codex","home":backup}},
        "provider_auth_fallbacks":{"codex":{"enabled":true,"fallback_profile":"backup"}}
    });
    std::fs::write(org, serde_yaml::to_string(&schema).unwrap()).unwrap();
    world.channels(json!({"codex":"4343"})).await;
    world.shaped("code", thread(), thread_writers).await;
    let reset = Utc::now().timestamp() + 3600;
    let full = json!([{"name":"5h","utilization":100,"reset":reset}]);
    codex_used(&world, full.clone()).await;
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let first = world.turn().await;
    assert_eq!(first.provider, "codex");
    let started = |run: &Value| run["state"] == "started";
    world.until(&first.run(), "run", started).await;
    let pool = world.site.pool.clone();
    let spend = async |provider: &str, profile: &str| {
        let insert = "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
                      VALUES ($1, $2, $3, EXTRACT(EPOCH FROM NOW())::BIGINT)";
        sqlx::query(insert)
            .bind(provider)
            .bind(profile)
            .bind(json!({"buckets":full}).to_string())
            .execute(&pool)
            .await
            .unwrap();
        refresh_provider_pressure_from_db(&pool).await;
    };
    spend("codex", "backup").await;
    world.finish_turn(&first, TerminalOutcome::Failed).await;
    let second = world.turn().await;
    assert_eq!(second.provider, "claude");
    assert_eq!(
        first.session.unwrap().cwd,
        second.session.as_ref().unwrap().cwd
    );
    world.until(&second.run(), "run", started).await;
    spend("claude", "default").await;
    world.finish_turn(&second, TerminalOutcome::Failed).await;
    let item = world.waits("code", "fix", "provider_limited").await;
    let attempts = world.runs(&item).await;
    assert_eq!(attempts.len(), 2);
    for run in attempts {
        assert_eq!(run["outcome"], "not_started");
        assert_eq!(
            run["check_after"]
                .as_str()
                .unwrap()
                .parse::<DateTime<Utc>>()
                .unwrap()
                .timestamp(),
            reset
        );
    }
    assert!(world.quiet());
    sqlx::query("DELETE FROM rate_limit_cache")
        .execute(&pool)
        .await
        .unwrap();
    refresh_provider_pressure_from_db(&pool).await;
    drop((repo, home_guard));
    world.close(server).await;
}

#[tokio::test]
async fn a_repair_whose_model_is_out_of_quota_starts_on_another_from_the_commit_pg() {
    let world = World::with(also_codex).await;
    let server = world.serve(SOON);
    let commits = |body: &mut Value| {
        body["pipeline"]["roles"]["writer"] = json!([codex(), headless()]);
        body["pipeline"]["stages"][0]["outputs"]["commit"] = json!("commit");
    };
    let makes = |text: &str, commit: &str| {
        let outputs = json!({"doc": {"text": text}, "commit": commit.repeat(40)});
        let handle = json!({"session": commit});
        let made = json!({"status": "ok", "outputs": outputs, "handle": handle});
        world.answers("lane-fix", &made);
    };
    makes("빈 글", "a");
    world.flag("check-fix.hold");
    world.shaped("code", codex(), commits).await;
    world.add("code", "fix", "초안").await;
    world.reached("check-fix", 1).await;
    codex_used(&world, json!([{"name": "7d", "utilization": 100}])).await;
    makes("초안", "b");
    world.lift("check-fix.hold");
    let whole = [&["make rejected", "check failed"][..], &PASSED].concat();
    assert_eq!(world.steps("code", "fix").await, whole);
    codex_used(&world, json!([])).await;
    let calls = world.called("lane-fix", 2).await;
    let given = |call: &Value| call["assignment"]["provider"].clone();
    assert_eq!([given(&calls[0]), given(&calls[1])], ["codex", "claude"]);
    let repair = &calls[1]["assignment"];
    assert_eq!(repair["base"], "a".repeat(40));
    assert_eq!(repair["previous_handle"], Value::Null);
    assert_eq!(repair["brief"], calls[0]["assignment"]["brief"]);
    assert_eq!(
        calls[1]["runs"][0]["feedback"][0]["reasons"],
        json!(["초안이 빠졌습니다"])
    );
    world.close(server).await;
}

#[tokio::test]
async fn at_the_weekly_work_line_a_model_still_judges_but_makes_nothing_new_pg() {
    let mut world = World::with(|source| {
        also_codex(source);
        source["projects"]["judge_eval"] = json!({"min_samples": 5});
    })
    .await;
    let tomorrow = Utc::now().timestamp() + 86_400;
    codex_used(
        &world,
        json!([{"name": "7d", "utilization": 95, "reset": tomorrow}]),
    )
    .await;
    let server = world.serve(SOON);
    let judged = |body: &mut Value| {
        body["pipeline"]["roles"]["writer"] = json!([codex(), headless()]);
        body["pipeline"]["roles"]["reviewer"] = json!([codex(), thread()]);
        body["pipeline"]["stages"][1] = json!({
            "id": "check", "name": "검사", "judges": "make", "criteria": "acceptance",
            "run": {"agent": "reviewer", "brief": "제목의 말이 들어 있는지 본다"}});
    };
    world.shaped("code", codex(), judged).await;
    world.add("code", "fix", "초안").await;
    let made = world.reached("lane-fix", 1).await;
    assert_eq!(made[0]["assignment"]["provider"], "claude");
    let sample = json!({
        "item": {"title": "제목", "acceptance": [{"id": "done", "text": "된다"}]},
        "reports": {"make": {"status": "ok", "outputs": {"doc": {"text": "초안"}}}},
        "expected": "fail"});
    let asked = json!({"stage": "check", "candidate": codex(), "samples": vec![sample; 5]});
    world.site.done("POST", "/projects/code/evals", asked).await;
    assert_eq!(world.steps("code", "fix").await, PASSED);
    let calls = world.called("lane-fix", 2).await;
    assert_eq!(calls[1]["assignment"]["provider"], "codex");
    let repo = world.repository();
    world.channels(json!({"codex": "4343"})).await;
    world.shaped("threads", thread(), thread_writers).await;
    world.add("threads", "new", "초안").await;
    assert_eq!(world.turn().await.provider, "claude");
    drop(repo);
    codex_used(&world, json!([])).await;
    world.close(server).await;
}

#[tokio::test]
async fn cancelling_a_live_registered_lane_starts_no_replacement_pg() {
    let (world, server) = registered_lane(json!({})).await;
    world.flag("host-hold");
    world.add("code", "cancel-live", "초안").await;
    let stopped = actual_lane_maker(&world, "code", "cancel-live", 0).await;
    actual_lane_finished(&world, &stopped, |run| run["state"] == "started").await;
    world.called("lane-host", 1).await;
    cancel_lane(&world, "cancel-live").await;
    let ended = actual_lane_finished(&world, &stopped, |run| run["outcome"].is_string()).await;
    assert_eq!(ended["outcome"], "cancelled");
    assert!(
        ended["handle"]["log"][0]
            .as_str()
            .unwrap()
            .ends_with("dispatch turn=1")
    );
    world.called("lane-host", 1).await;
    world.lift("host-hold");
    world.close(server).await;
}

#[tokio::test]
async fn a_registered_lane_starts_once_when_its_host_recovers_pg() {
    let (world, server) = registered_lane(json!({})).await;
    world.flag("host-unavailable");
    world.add("code", "unreachable", "초안").await;
    let unreachable = actual_lane_maker(&world, "code", "unreachable", 0).await;
    actual_lane_finished(&world, &unreachable, |run| run["state"] == "unknown").await;
    world.called("lane-host", 0).await;
    let folder = world
        .tools
        .path()
        .join("lane-state")
        .join(unreachable["id"].as_str().unwrap());
    let private = folder.join("native.log");
    std::fs::write(&private, "2026-01-01T00:00:00Z dispatch turn=9\n").unwrap();
    std::os::unix::fs::symlink(&private, folder.join("run.log")).unwrap();
    world.lift("host-unavailable");
    let result = actual_lane_finished(&world, &unreachable, |run| run["outcome"].is_string()).await;
    assert_eq!(result["handle"]["log"], json!([]));
    assert_eq!(
        std::fs::read_to_string(private).unwrap(),
        "2026-01-01T00:00:00Z dispatch turn=9\n"
    );
    assert_eq!(world.steps("code", "unreachable").await, PASSED);
    world.called("lane-host", 1).await;
    world.close(server).await;
}

#[tokio::test]
async fn a_finish_stop_keeps_the_lane_turn_it_found_and_starts_no_other_pg() {
    let (world, server) = registered_lane(json!({})).await;
    let once = |body: &mut Value| body["pipeline"]["stages"][0]["limit"] = json!(1);
    for (id, plan, turns, outcome) in [
        ("unstarted", json!({}), 0, "cancelled"),
        ("quota", json!({"quota": ["first"]}), 1, "cancelled"),
        ("unsubmitted", json!({"omit": true}), 1, "errored"),
    ] {
        let hold = ["host-hold", "host-unavailable"][usize::from(turns == 0)];
        let begun = ["unknown", "started"][turns];
        let before = world.calls("lane-host").len();
        world.file("host-plan", &plan.to_string());
        world.flag(hold);
        world.shaped(id, headless(), once).await;
        world.add(id, id, "초안").await;
        let run = actual_lane_maker(&world, id, id, 0).await;
        actual_lane_finished(&world, &run, |run| run["state"] == begun).await;
        world.called("lane-host", before + turns).await;
        let path = format!("/projects/{id}");
        let stop = json!({"mode": "finish", "reason": "점검"});
        world.site.done("POST", &format!("{path}/stop"), stop).await;
        world.lift(hold);
        let ended = actual_lane_finished(&world, &run, |run| run["outcome"].is_string()).await;
        assert_eq!(ended["outcome"], outcome, "{id}");
        world.called("lane-host", before + turns).await;
        let stopped = |project: &Value| project["control"] == "stopped";
        world.until(&path, "project", stopped).await;
    }
    world.file("host-plan", "{}");
    let resume = json!({"reason": "끝"});
    world
        .site
        .done("POST", "/projects/unstarted/resume", resume)
        .await;
    let made = actual_lane_maker(&world, "unstarted", "unstarted", 1).await;
    actual_lane_finished(&world, &made, |run| run["outcome"].is_string()).await;
    let whole = [&["make cancelled"][..], &PASSED].concat();
    assert_eq!(world.steps("unstarted", "unstarted").await, whole);
    world.close(server).await;
}

#[tokio::test]
async fn a_finish_stop_during_a_lane_poll_wakes_the_runner_again_pg() {
    let (world, server) = registered_lane(json!({})).await;
    let config = crate::config::snapshot().unwrap();
    world.flag("host-hold");
    world.add("code", "late", "초안").await;
    let run = actual_lane_maker(&world, "code", "late", 0).await;
    let polled = |run: &Value| run["state"] == "started" && !run["check_after"].is_null();
    actual_lane_finished(&world, &run, polled).await;
    drop(server);
    let due = "UPDATE stage_runs SET check_after = NOW() WHERE id = $1";
    world.sql(due, &run).await;

    let runner = world.runner();
    let log = runner
        .dir
        .join(format!("{}.log", run["id"].as_str().unwrap()));
    std::fs::write(&log, "unread").unwrap();
    let launching = runner.launching.lock().await;
    let (_, polls) = runner.round(&config).await.unwrap();
    let looked = async || match std::fs::metadata(&log).unwrap().len() {
        0 => Ok(()),
        size => Err(size.to_string()),
    };
    poll_within(looked, WAIT_CAP, "a lane poll in progress")
        .await
        .unwrap();
    let stop = json!({"mode": "finish", "reason": "점검"});
    world.site.done("POST", "/projects/code/stop", stop).await;
    let (_, overlapped) = runner.round(&config).await.unwrap();
    for call in overlapped {
        call.await.unwrap();
    }
    drop(launching);
    for call in polls {
        call.await.unwrap();
    }
    let woken = tokio::time::timeout(SOON, runner.called.notified()).await;
    assert!(woken.is_ok(), "the stopped lane waits for the fallback");

    world.lift("host-hold");
    let server = world.serve(SOON);
    actual_lane_finished(&world, &run, |run| run["outcome"].is_string()).await;
    let stopped = |project: &Value| project["control"] == "stopped";
    world.until("/projects/code", "project", stopped).await;
    world.called("lane-host", 1).await;
    world.close(server).await;
}

#[tokio::test]
async fn registered_lanes_use_the_same_model_and_effort_on_mac_and_wsl_pg() {
    let (world, server) = registered_lane(json!({})).await;
    world.add("code", "mac-host", "초안").await;
    let mac = actual_lane_maker(&world, "code", "mac-host", 0).await;
    actual_lane_finished(&world, &mac, |run| run["outcome"].is_string()).await;

    let mut writer = headless();
    writer["lane"] = json!("lane-wsl");
    world.project("wsl", writer).await;
    world.add("wsl", "other-host", "초안").await;
    let run = actual_lane_maker(&world, "wsl", "other-host", 0).await;
    let finished = actual_lane_finished(&world, &run, |run| run["outcome"].is_string()).await;
    assert_eq!(finished["handle"]["host"], "wsl");
    assert!(
        finished["handle"]["log"][1]
            .as_str()
            .unwrap()
            .ends_with("exit turn=1 code=0")
    );
    assert_eq!(world.steps("wsl", "other-host").await, PASSED);
    let calls = world.called("lane-host", 2).await;
    let first = &calls[0]["args"];
    assert_eq!(calls[1]["args"]["--host"], "wsl");
    assert_eq!(calls[1]["args"]["--model"], first["--model"]);
    assert_eq!(calls[1]["args"]["--effort"], first["--effort"]);
    let snapshots = world.calls("lane-snapshot");
    assert!(snapshots.iter().any(|by| by["host"] == "mac"));
    assert!(snapshots.iter().any(|by| by["host"] == "wsl"));
    world.close(server).await;
}

#[tokio::test]
async fn a_moved_run_keeps_the_tools_of_the_workspace_it_began_in_pg() {
    let split = |source: &mut Value| {
        let mut far = source["workspaces"]["lab"].clone();
        far["tools_dir"] = json!("/nonexistent/far");
        source["workspaces"]["far"] = far;
    };
    let world = World::with(split).await;
    let server = world.serve(SOON);
    world.answers("lane-first", &pending(json!({"session": "first"})));
    world.project("code", headless()).await;
    let far = |body: &mut Value| body["project"]["workspace_id"] = json!("far");
    world.shaped("tools", headless(), far).await;
    world.add("code", "first", "초안").await;
    let started = |runs: &Value| runs[0]["state"] == "started";
    world.until("/project-runs", "runs", started).await;
    let path = "/projects/code/items/first";
    let revision = world.site.get(path).await["item"]["revision"].take();
    let to = json!({"to_project": "tools", "expected_revision": revision, "reason": "옮긴다"});
    world.site.done("POST", &format!("{path}/move"), to).await;
    let calls = world.calls("lane-first").len();
    world.reached("lane-first", calls + 2).await;
    world.lift("lane-first.answer");
    assert_eq!(world.steps("tools", "first").await, PASSED);
    world.close(server).await;
}

#[tokio::test]
async fn a_lane_starts_from_the_commit_it_repairs_or_builds_on_pg() {
    let world = World::open().await;
    let server = world.serve(FALLBACK);
    let commits = |body: &mut Value| {
        let stages = &mut body["pipeline"]["stages"];
        stages[0]["outputs"]["commit"] = json!("commit");
        stages[2]["outputs"] = stages[0]["outputs"].clone();
        stages[2]["run"] = json!({"agent": "writer", "brief": "이어서 만든다"});
    };
    let makes = |text: &str, commit: &str| {
        let outputs = json!({"doc": {"text": text}, "commit": commit.repeat(40)});
        world.answers("lane-fix", &json!({"status": "ok", "outputs": outputs}));
    };
    makes("빈 글", "a");
    world.flag("check-fix.hold");
    world.shaped("code", headless(), commits).await;
    world.add("code", "fix", "초안").await;
    world.reached("check-fix", 1).await;
    makes("초안", "b");
    world.lift("check-fix.hold");
    let whole = [&["make rejected", "check failed"][..], &PASSED].concat();
    assert_eq!(world.steps("code", "fix").await, whole);
    let calls = world.called("lane-fix", 3).await;
    let bases = calls.iter().map(|by| by["assignment"]["base"].as_str());
    let (first, second) = ("a".repeat(40), "b".repeat(40));
    assert_eq!(
        bases.collect::<Vec<_>>(),
        [None, Some(&*first), Some(&*second)]
    );
    let branches = calls.iter().map(|by| &by["assignment"]["branch"]);
    let branches: BTreeSet<_> = branches.map(Value::to_string).collect();
    assert_eq!(branches.len(), 1, "{branches:?}");
    let judged = &calls[2]["runs"][0]["verdicts"][0];
    assert_eq!(
        (&judged["stage"], &judged["outcome"]),
        (&json!("check"), &json!("passed"))
    );
    world.close(server).await;
}

#[tokio::test]
async fn a_run_on_a_lost_node_waits_for_it_while_others_go_on_pg() {
    let mut world = World::open().await;
    world.flag("land-fix.hold");
    let seen = "INSERT INTO worker_nodes (instance_id, last_heartbeat_at) VALUES ('there', NOW())
                ON CONFLICT (instance_id) DO UPDATE SET last_heartbeat_at = NOW()";
    let gone = "UPDATE worker_nodes SET last_heartbeat_at = NOW() - INTERVAL '1 hour'";
    let pool = world.site.pool.clone();
    sqlx::query(seen).execute(&pool).await.unwrap();
    world.project("code", headless()).await;
    world.add("code", "fix", "초안").await;
    world.node = "there";
    let lost = world.serve(FALLBACK);
    world.called("land-fix", 1).await;
    drop(lost);
    sqlx::query(gone).execute(&pool).await.unwrap();

    world.node = "here";
    let other = world.serve(SOON);
    let doubted = |runs: &Value| {
        let mut runs = runs.as_array().unwrap().iter();
        runs.any(|run| run["state"] == "unknown")
    };
    world.until("/project-runs", "runs", doubted).await;
    world.add("code", "other", "초안").await;
    assert_eq!(world.steps("code", "other").await, PASSED);
    world.called("land-fix", 1).await;
    drop(other);

    world.lift("land-fix.hold");
    sqlx::query(seen).execute(&pool).await.unwrap();
    world.node = "there";
    let back = world.serve(SOON);
    assert_eq!(world.steps("code", "fix").await, PASSED);
    world.called("land-fix", 2).await;
    world.close(back).await;
}

#[tokio::test]
async fn only_a_listed_node_runs_the_tools_of_a_workspace_pg() {
    const LATE: &str =
        "UPDATE stage_runs SET reserved_at = NOW() - INTERVAL '11 minutes' WHERE id = $1";
    let split = |source: &mut Value| {
        source["projects"]["resources"] = json!({"lane": 1, "far": 1, "land": 1});
        let mut far = source["workspaces"]["lab"].clone();
        far["nodes"] = json!(["there"]);
        far["tools"]["lane"]["resource"] = json!("far");
        source["workspaces"]["far"] = far;
        source["workspaces"]["lab"]["tools"]["land"]["resource"] = json!("land");
    };
    let mut world = World::with(split).await;
    let here = world.serve(SOON);
    world.flag("land-holds.hold");
    world.project("code", headless()).await;
    world.add("code", "holds", "초안").await;
    world.called("land-holds", 1).await;
    world.add("code", "queued", "초안").await;
    let both = |runs: &Value| runs.as_array().unwrap().len() == 2;
    let path = "/project-runs?stage=land";
    let queued = world.until(path, "runs", both).await[0].take();
    world.sql(LATE, &queued).await;

    let far = |body: &mut Value| body["project"]["workspace_id"] = json!("far");
    world.shaped("far", headless(), far).await;
    world.add("far", "waits", "초안").await;
    let item = world.status("far", "waits", "running").await;
    let run = world.runs(&item).await.pop().unwrap();
    world.sql(LATE, &run).await;
    world.waits("far", "waits", "no_node").await;
    let item = world.status("code", "queued", "running").await;
    let why = item["status_reason"].to_string();
    assert!(!why.contains("no_node"), "{why}");
    let mut config = (*world.site.config).clone();
    config.projects.resources.remove("land").unwrap();
    install(config);
    world.waits("code", "queued", "no_node").await;
    install((*world.site.config).clone());
    world.lift("land-holds.hold");
    assert_eq!(world.steps("code", "holds").await, PASSED);
    world.status("code", "queued", "done").await;
    assert!(world.calls("lane-waits").is_empty());

    world.node = "there";
    let there = world.serve(SOON);
    assert_eq!(world.steps("far", "waits").await, PASSED);
    world.called("lane-waits", 1).await;
    drop(there);
    world.close(here).await;
}

#[tokio::test]
async fn items_landed_together_send_back_only_the_one_that_fails_pg() {
    let world = World::open().await;
    let server = world.serve(FALLBACK);
    let together = |body: &mut Value| body["pipeline"]["stages"][2]["run"]["tool"] = json!("ship");
    world.shaped("code", headless(), together).await;
    world.add("code", "good", "초안").await;
    world.add("code", "bad", "제목").await;
    assert_eq!(world.steps("code", "good").await, PASSED);
    world.add("code", "late", "초안").await;
    assert_eq!(world.steps("code", "late").await, PASSED);
    let bad = world.steps("code", "bad").await;
    assert_eq!(bad, [MISSED, PASSED].concat());
    let mut sizes = Vec::new();
    for (id, times) in [("good", 1), ("bad", 2), ("late", 1)] {
        let calls = world.called(&format!("ship-{id}"), times).await;
        sizes.extend(calls.iter().map(|by| by["together"].clone()));
    }
    assert_eq!(sizes, [2, 2, 2, 2]);
    world.close(server).await;
}

#[tokio::test]
async fn video_and_voice_join_only_after_both_pass_and_repair_only_voice_pg() {
    let mut world = World::with(|source| {
        for name in [
            "storyboard",
            "frame",
            "frame_check",
            "video",
            "voice",
            "voice_check",
            "compose",
        ] {
            source["workspaces"]["lab"]["tools"][name] =
                json!({"argv": ["worker.py"], "measures": ["score"]});
        }
    })
    .await;
    for (name, value) in [
        ("storyboard", "scenes"),
        ("frame", "still"),
        ("video", "clip"),
        ("voice", "first"),
        ("compose", "rough"),
    ] {
        world.answers(
            &format!("{name}-movie"),
            &json!({"status": "ok", "outputs": {"doc": {"text": value}}}),
        );
    }
    world.answers(
        "lane-movie",
        &json!({"status": "ok", "outputs": {"doc": {"text": "edited"}}}),
    );
    world.answers(
        "frame_check-movie",
        &json!({"status": "ok", "measures": {"score": 1}}),
    );
    world.answers(
        "voice_check-movie",
        &json!({"status": "ok", "measures": {"score": 0}}),
    );
    for name in ["frame_check", "video", "voice", "voice_check"] {
        world.flag(&format!("{name}-movie.hold"));
    }
    world.shaped("branches", thread(), |body| {
        body["pipeline"]["roles"]["editor"] = json!([headless()]);
        body["pipeline"]["stages"] = json!([
            {"id": "script", "name": "Script", "run": {"agent": "writer", "brief": "draft"}, "outputs": {"doc": "data"}},
            {"id": "storyboard", "name": "Storyboard", "needs": ["script"], "run": {"tool": "storyboard"}, "outputs": {"doc": "data"}},
            {"id": "frame", "name": "Frame", "needs": ["storyboard"], "run": {"tool": "frame"}, "outputs": {"doc": "data"}},
            {"id": "frame_check", "name": "Frame check", "judges": "frame", "run": {"tool": "frame_check"}, "pass": [{"measure": "score", "op": ">=", "value": 1}]},
            {"id": "video", "name": "Video", "needs": ["frame"], "run": {"tool": "video"}, "outputs": {"doc": "data"}},
            {"id": "voice", "name": "Voice", "needs": ["storyboard"], "run": {"tool": "voice"}, "outputs": {"doc": "data"}},
            {"id": "voice_check", "name": "Voice check", "judges": "voice", "run": {"tool": "voice_check"}, "pass": [{"measure": "score", "op": ">=", "value": 1}]},
            {"id": "compose", "name": "Compose", "needs": ["video", "voice"], "run": {"tool": "compose"}, "outputs": {"doc": "data"}},
            {"id": "edit", "name": "Edit", "needs": ["compose"], "run": {"agent": "editor", "brief": "edit"}, "outputs": {"doc": "data"}}
        ]);
    }).await;
    let server = world.serve(SOON);
    world.add("branches", "movie", "story").await;
    let script = world.turn().await;
    world.write(&script).await;
    world.called("frame_check-movie", 1).await;
    world.called("voice-movie", 1).await;
    assert!(world.calls("video-movie").is_empty());
    world.lift("frame_check-movie.hold");
    world.called("video-movie", 1).await;
    assert_eq!(world.calls("voice-movie").len(), 1);
    assert!(world.calls("compose-movie").is_empty());
    world.lift("video-movie.hold");
    world
        .until("/project-runs", "runs", |runs| {
            runs.as_array()
                .unwrap()
                .iter()
                .any(|run| run["stage_id"] == "video" && run["outcome"] == "passed")
        })
        .await;
    assert!(world.calls("compose-movie").is_empty());
    world.lift("voice-movie.hold");
    world.called("voice_check-movie", 1).await;
    world.answers(
        "voice-movie",
        &json!({"status": "ok", "outputs": {"doc": {"text": "second"}}}),
    );
    world.flag("voice-movie.hold");
    world.lift("voice_check-movie.hold");
    world.called("voice-movie", 2).await;
    assert_eq!(world.calls("voice_check-movie").len(), 1);
    assert!(world.calls("compose-movie").is_empty());
    world.answers(
        "voice_check-movie",
        &json!({"status": "ok", "measures": {"score": 1}}),
    );
    world.lift("voice-movie.hold");
    let steps = world.steps("branches", "movie").await;
    assert!(steps.contains(&"voice_check failed".to_owned()));
    assert_eq!(steps.iter().filter(|by| *by == "compose passed").count(), 1);
    for (name, count) in [
        ("storyboard", 1),
        ("frame", 1),
        ("frame_check", 1),
        ("video", 1),
        ("voice", 2),
        ("voice_check", 2),
        ("compose", 1),
        ("lane", 1),
    ] {
        world.called(&format!("{name}-movie"), count).await;
    }
    let compose = world.calls("compose-movie");
    let inputs = &compose[0]["runs"][0]["inputs"];
    assert_eq!(inputs["video"]["doc"]["value"]["text"], "clip");
    assert_eq!(inputs["voice"]["doc"]["value"]["text"], "second");
    assert!(world.quiet());
    world.close(server).await;
}

#[tokio::test]
async fn deployment_receipt_starts_the_headless_verifier_without_a_coordinator_pg() {
    let mut world = World::with(|source| {
        source["workspaces"]["lab"]["tools"]["deploy_receipt"] = json!({"argv": ["worker.py"]});
        source["projects"]["judge_eval"] = json!({"min_samples": 5});
    })
    .await;
    let commit = "a".repeat(40);
    world.answers(
        "land-release",
        &json!({"status": "ok", "outputs": {"main_commit": commit}}),
    );
    world.answers(
        "deploy_receipt-release",
        &json!({"status": "ok", "outputs": {"rollout": {"deployed": commit}}}),
    );
    world.answers("lane-release", &json!({"status": "ok", "criteria": [{"id": "done", "pass": true, "reason": "fixture receipt"}]}));
    world.flag("deploy_receipt-release.hold");
    world.shaped("release", thread(), |body| {
        body["pipeline"]["roles"]["verifier"] = json!([headless()]);
        body["pipeline"]["stages"] = json!([
            {"id": "make", "name": "Make", "run": {"agent": "writer", "brief": "draft"}, "outputs": {"doc": "data"}},
            {"id": "merge", "name": "Merge", "needs": ["make"], "run": {"tool": "land"}, "outputs": {"main_commit": "commit"}},
            {"id": "deploy", "name": "Deploy", "needs": ["merge"], "run": {"tool": "deploy_receipt"}, "outputs": {"rollout": "data"}},
            {"id": "verify", "name": "Verify", "judges": "deploy", "needs": ["merge"], "run": {"agent": "verifier", "brief": "check deployment"}, "criteria": "acceptance"}
        ]);
    }).await;
    let sample = json!({
        "item": {"title": "undeployed", "acceptance": [{"id": "done", "text": "deployed"}]},
        "reports": {
            "make": {"status": "ok", "outputs": {"doc": {"text": "draft"}}},
            "merge": {"status": "ok", "outputs": {"main_commit": commit}},
            "deploy": {"status": "ok", "outputs": {"rollout": {"deployed": "b".repeat(40)}}}},
        "expected": "fail"});
    let evals = "/projects/release/evals";
    let asked = json!({"stage": "verify", "candidate": headless(), "samples": vec![sample; 5]});
    let asked = world.site.done("POST", evals, asked).await;
    let batch = &asked["batch"].as_str().unwrap()[..8];
    for index in 0..5 {
        world.answers(
            &format!("lane-eval-{batch}-{index}"),
            &json!({"status": "ok", "criteria": [{"id": "done", "pass": false, "reason": "another commit is deployed"}]}),
        );
    }
    let server = world.serve(SOON);
    let agreed = |evals: &Value| evals[0]["payload"]["agreement"] == 1.0;
    world.until(evals, "evals", agreed).await;
    world.add("release", "release", "release").await;
    let make = world.turn().await;
    world.write(&make).await;
    world.called("deploy_receipt-release", 1).await;
    assert!(world.calls("lane-release").is_empty());
    assert!(world.quiet());
    world.lift("deploy_receipt-release.hold");
    assert_eq!(
        world.steps("release", "release").await,
        [
            "make passed",
            "merge passed",
            "deploy passed",
            "verify passed"
        ]
    );
    let lane = world.called("lane-release", 1).await;
    let assignment = &lane[0]["assignment"];
    assert_eq!(assignment["base"], commit);
    let input = &lane[0]["runs"][0]["inputs"];
    assert_eq!(input["merge"]["main_commit"]["hash"], commit);
    assert_eq!(input["deploy"]["rollout"]["value"]["deployed"], commit);
    assert!(world.quiet());
    world.close(server).await;
}

async fn ci_history() -> World {
    let world = World::with(|source| {
        source["workspaces"]["lab"]["tools"]["ci_status"] = json!({
            "argv": ["worker.py"], "measures": ["required_failed", "required_missing"], "fail_classes": ["common"]
        });
    }).await;
    world.shaped("ci-history", thread(), |body| {
        body["pipeline"]["stages"] = json!([
            {"id": "make", "name": "Make", "run": {"agent": "writer", "brief": "draft"}, "outputs": {"doc": "data"}},
            {"id": "land", "name": "Land", "needs": ["make"], "run": {"tool": "land"}, "outputs": {"main": "data"}},
            {"id": "ci", "name": "CI", "judges": "land", "run": {"tool": "ci_status"}, "pass": [{"measure": "required_failed", "op": "==", "value": 0}, {"measure": "required_missing", "op": "==", "value": 0}], "on_fail": {"default": "make", "common": "ci"}}
        ]);
    }).await;
    world
}

fn ci_failed(tests: &[&str]) -> Value {
    json!({"status": "ok", "measures": {"required_failed": 1, "required_missing": 0, "ci_failure_evidence": {"complete": true, "observations": []}}, "failures": [{"class": "default", "tests": tests, "reasons": ["failed tests"]}]})
}

#[tokio::test]
async fn ci_history_from_another_item_allows_only_one_retry_on_the_same_input_pg() {
    let mut world = ci_history().await;
    let passed = json!({"status": "ok", "measures": {"required_failed": 0, "required_missing": 0}});
    let server = world.serve(SOON);
    for (item, tests, count) in [
        ("other", vec!["suite::old"], 1),
        ("target", vec!["suite::old"], 2),
        ("mixed", vec!["suite::old", "suite::new"], 1),
    ] {
        let name = format!("ci_status-{item}");
        world.answers(&name, &ci_failed(&tests));
        world.add("ci-history", item, item).await;
        let first = world.turn().await;
        world.write(&first).await;
        let repair = world.turn().await;
        assert_ne!(repair.origin, first.origin);
        world.called(&name, count).await;
        assert_eq!(world.calls(&format!("land-{item}")).len(), 1);
        world.answers(&name, &passed);
        world.write(&repair).await;
        let done = world.status("ci-history", item, "done").await;
        let runs = world.runs(&done).await;
        let classes: Vec<_> = runs
            .iter()
            .filter(|run| run["stage_id"] == "ci" && run["outcome"] == "failed")
            .map(|run| run["failures"][0]["class"].as_str().unwrap())
            .collect();
        let expected = if count == 2 {
            vec!["common", "default"]
        } else {
            vec!["default"]
        };
        assert_eq!(classes, expected);
        world.called(&name, count + 1).await;
    }
    world.close(server).await;
}

#[tokio::test]
async fn a_coordinator_ci_report_is_judged_by_the_stored_history_of_other_items_pg() {
    let mut world = ci_history().await;
    let server = world.serve(SOON);
    let mut partial = ci_failed(&["suite::old"]);
    partial["measures"]["ci_failure_evidence"]["complete"] = json!(false);
    world.answers("ci_status-other", &partial);
    world.add("ci-history", "other", "other").await;
    let first = world.turn().await;
    world.write(&first).await;
    let repair = world.turn().await;
    let passed = json!({"status": "ok", "measures": {"required_failed": 0, "required_missing": 0}});
    world.answers("ci_status-other", &passed);
    world.write(&repair).await;
    world.status("ci-history", "other", "done").await;
    let owner = json!({"owner": "coord", "reason": "이관"});
    let path = "/projects/ci-history/stages/ci/owner";
    world.site.done("PUT", path, owner).await;

    let mut forged = ci_failed(&["suite::never_seen"]);
    forged["measures"]["ci_failure_evidence"] = json!({"complete": true, "repo": "Owner/Repo", "observations": [{
        "test": "suite::never_seen", "repo": "Owner/Repo", "source": "item",
        "item_uid": "00000000-0000-0000-0000-000000000099", "run_id": "forged", "failed_at": Utc::now()
    }]});
    let reports = [("forged", forged), ("known", ci_failed(&["suite::old"]))];
    for (item, _) in &reports {
        world.add("ci-history", item, item).await;
        let turn = world.turn().await;
        world.write(&turn).await;
        let path = format!("/projects/ci-history/items/{item}");
        let uid = world.site.get(&path).await["item"]["uid"].take();
        let landed = |runs: &Value| {
            let mut runs = runs.as_array().unwrap().iter();
            runs.any(|run| {
                run["item_uid"] == uid && run["stage_id"] == "land" && run["outcome"] == "passed"
            })
        };
        world.until("/project-runs", "runs", landed).await;
    }
    let mut classes = Vec::new();
    for (item, report) in reports {
        let path = format!("/projects/ci-history/items/{item}/runs");
        let claimed = world.site.done("POST", &path, json!({"stage": "ci"})).await;
        let id = claimed["run"]["id"].as_str().unwrap();
        let path = format!("/project-runs/{id}/result");
        let sent = world.site.done("POST", &path, json!({"report": report}));
        classes.push(sent.await["run"]["failures"][0]["class"].clone());
    }
    assert_eq!(classes, ["default", "common"]);
    world.close(server).await;
}

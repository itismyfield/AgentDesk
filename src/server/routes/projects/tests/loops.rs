use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

use chrono::Utc;
use tokio::sync::watch;

use super::world::{PASSED, SOON, World, headless, pending, reasons, thread};
use super::*;
use crate::config_live_reload::install;
use crate::services::discord::pg_wakeup::FALLBACK;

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

    let after = json!({"expected_revision": 1, "depends_on": ["first"]});
    let path = "/projects/code/items/then";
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
async fn a_closed_issue_starts_over_when_it_is_opened_again_pg() {
    const WHY: &str = "아직 눌리지 않습니다";
    let mut world = World::open().await;
    world.project("code", thread()).await;
    world.sync("OPEN", "", "").await;
    world.status("code", "issue-7", "ready").await;
    let half = json!({"id": "half", "title": "반쪽", "repo": "owner/repo", "issue_number": 7});
    world.site.done("POST", "/projects/code/items", half).await;
    world.sync("CLOSED", "ClosedEvent", "").await;
    for id in ["issue-7", "half"] {
        world.status("code", id, "cancelled").await;
    }
    let server = world.serve(FALLBACK);
    world.sync("OPEN", "ReopenedEvent", "").await;
    let turn = world.turn().await;
    world.write(&turn).await;
    assert_eq!(world.steps("code", "issue-7").await, PASSED);
    world.sync("CLOSED", "ClosedEvent", "").await;
    world.status("code", "issue-7", "done").await;
    world.status("code", "half", "cancelled").await;
    assert!(world.quiet());

    world.body = "## DoD\n- [ ] 눌린다\n- [ ] 저장된다";
    let trusted = json!({"body": WHY, "authorAssociation": "MEMBER",
        "author": {"__typename": "User", "login": "member"}});
    let untrusted = [
        ("CONTRIBUTOR", json!({"__typename": "User", "login": "another"})),
        ("NONE", json!({"__typename": "User", "login": "github-actions"})),
        ("NONE", json!({"__typename": "Bot", "login": "other-actions"})),
        ("OWNER", Value::Null),
        ("MEMBER", json!({"__typename": "User"})),
    ].map(|(association, author)| json!({"body": "다른 이유", "authorAssociation": association, "author": author}));
    let mut comments = vec![trusted];
    comments.extend(untrusted.iter().cycle().take(20).cloned());
    world.sync_comments("OPEN", "ReopenedEvent", comments).await;
    let turn = world.turn().await;
    let given = world.write(&turn).await;
    assert_eq!(given["item"]["body"], world.body);
    let wanted = given["criteria"].as_array().unwrap().iter();
    let wanted: Vec<_> = wanted.map(|by| &by["text"]).collect();
    assert_eq!(wanted, ["눌린다", "저장된다"]);
    let given = reasons(&given);
    assert!(given.len() == 1 && given[0].ends_with(WHY), "{given:?}");
    let again = world.steps("code", "issue-7").await;
    assert_eq!(again[1..], [&PASSED[1..], &PASSED[..]].concat());
    let landed = world.called("land-issue-7", 2).await;
    let left = landed
        .iter()
        .map(|by| &by["runs"][0]["item"]["open_siblings"]);
    assert_eq!(left.collect::<Vec<_>>(), [1, 1]);
    let old = json!({"createdAt": Utc::now() - chrono::Duration::minutes(2),
        "body": "오래된 사유", "authorAssociation": "OWNER",
        "author": {"__typename": "User", "login": "owner"}});
    let bot = json!({"body": "자동 검사", "authorAssociation": "NONE",
        "author": {"__typename": "Bot", "login": "github-actions"}});
    for (candidate, expected) in [
        (bot, "GitHub 이슈가 다시 열렸습니다. 자동 검사"),
        (old, "GitHub 이슈가 다시 열렸습니다."),
    ] {
        let mut comments = vec![candidate];
        comments.extend_from_slice(&untrusted);
        world.sync_comments("OPEN", "ReopenedEvent", comments).await;
        let turn = world.turn().await;
        let given = world.write(&turn).await;
        let why = reasons(&given);
        assert!(why.contains(&expected), "{why:?}");
        assert!(
            !why.iter()
                .any(|s| s.contains("다른 이유") || s.contains("오래된 사유"))
        );
        world.steps("code", "issue-7").await;
    }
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
    let steps = world.trace("code", "issue-7", "cancelled").await;
    assert_eq!(steps, ["make passed", "check passed", "land cancelled"]);
    world.close(server).await;
}

#[tokio::test]
async fn a_moved_item_takes_its_issue_to_the_new_parent_pg() {
    let mut world = World::open().await;
    for id in ["code", "tools"] {
        world.project(id, headless()).await;
    }
    let bare = |body: &mut Value| body["project"]["umbrella_issue"] = Value::Null;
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

#[tokio::test]
async fn a_lost_lane_wrapper_is_reprobed_without_replacing_its_session_pg() {
    let world = World::open().await;
    let server = world.serve(SOON);
    world.project("code", headless()).await;
    let session = "fixture-session";
    let first = json!({"session": session, "account": "first"});
    world.answers("lane-held", &pending(first.clone()));
    world.add("code", "held", "초안").await;
    let runs = world
        .until("/project-runs", "runs", |by| by[0]["handle"] == first)
        .await;
    let path = format!("/project-runs/{}", runs[0]["id"].as_str().unwrap());
    world.flag("lane-held.terminated");
    let lost = world
        .until(&path, "run", |by| by["state"] == "unknown")
        .await;
    assert_eq!(lost["handle"], first);
    assert_eq!(lost["node_id"], runs[0]["node_id"]);
    assert!(lost["outcome"].is_null());
    drop(server);

    world.lift("lane-held.terminated");
    let second = json!({"session": session, "account": "second",
        "blocked": {"first": "2099-01-01T00:00:00Z"}});
    world.answers("lane-held", &pending(second.clone()));
    world
        .sql(
            "UPDATE stage_runs SET check_after = NOW() WHERE id = $1",
            &lost,
        )
        .await;
    let server = world.serve(SOON);
    let resumed = world.until(&path, "run", |by| by["handle"] == second).await;
    assert_eq!(resumed["state"], "started");
    assert!(resumed["outcome"].is_null());
    world.lift("lane-held.answer");
    assert_eq!(world.steps("code", "held").await, PASSED);
    let calls = world.calls("lane-held");
    assert!(calls.iter().all(|by| by["runs"][0]["run_id"] == lost["id"]));
    assert_eq!(
        calls
            .iter()
            .filter(|by| by["runs"][0]["handle"].is_null())
            .count(),
        1
    );
    let last = &calls.last().unwrap()["runs"][0];
    assert_eq!(last["handle"], second);
    assert_eq!(last["resume"], true);
    assert_eq!(
        calls.last().unwrap()["accounts"]["blocked"],
        second["blocked"]
    );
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
    for host in ["mac", "wsl"] {
        top_lane_rounds(host).await;
    }
}

async fn top_lane_rounds(host: &str) {
    let world = World::with(|config| {
        config["workspaces"]["lab"]["tools"]["lane"]["argv"] = json!(["worker.py", host]);
    })
    .await;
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
    let mut top = headless();
    top["level"] = json!("top");
    world.shaped("code", top, commits).await;
    let item = json!({"id": "fix", "title": "초안", "priority": "1", "level": "top",
        "acceptance": [{"id": "done", "text": "된다"}]});
    world.site.done("POST", "/projects/code/items", item).await;
    world.reached("check-fix", 1).await;
    makes("초안", "b");
    world.lift("check-fix.hold");
    let whole = [&["make rejected", "check failed"][..], &PASSED].concat();
    assert_eq!(world.steps("code", "fix").await, whole);
    let calls = world.called("lane-fix", 3).await;
    for (round, call) in calls[..2].iter().enumerate() {
        assert_eq!(call["runs"][0]["stage"]["round"], json!(round + 1));
        assert_eq!(call["argv"], json!([host]));
        assert_eq!(call["assignment"]["model"], "claude-opus-5-6");
        assert_eq!(call["assignment"]["effort"], "max");
    }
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

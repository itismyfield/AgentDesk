use std::sync::atomic::Ordering;

use chrono::{DateTime, Utc};
use tokio::sync::watch;

use super::world::{CommentFault, PASSED, SOON, World, codex, headless, pending, reasons, thread};
use super::*;
use crate::config_live_reload::install;
use crate::db::global_stop;
use crate::services::chat::pg_wakeup::FALLBACK;
use crate::services::project_engine::Engine;
use crate::services::provider_usage::snapshots::refresh_provider_pressure_from_db;

#[cfg(target_os = "linux")]
mod runner_thread;

pub(super) async fn ready_input_worker(pool: &sqlx::PgPool, node: &str, provider: &str) {
    use crate::services::cluster::node_registry::force_kill::Authority;

    let now = Utc::now().timestamp_millis();
    let caps = json!({
        "intake_worker":{"enabled":true,"providers":[provider],"features":["execution_requirements_v1","preserve_on_cancel_v1"]},
        "intake_poller":{(provider):now},"routing_owner":{"control":[provider],"rest":[provider]},
        "execution_readiness":{"schema":1,"boot_id":"fixture","observed_at_ms":now,"expires_at_ms":now+120000,
            "os":"linux","arch":"x86_64","runtime_profile":"worker","release":{},
            "providers":{(provider):{"cli_usable":true,"credential_profiles":{"default":true},
                "authentication_verified":false,"quota_verified":false}},
            "tools":{},"repositories":{},"backends":["process"],"disk_free_bytes":null}
    });
    Authority::register_for_test(pool, node, false, caps).await;
}

const MISSED: [&str; 4] = [
    "make rejected",
    "check passed",
    "land passed",
    "verify failed",
];

#[tokio::test]
async fn lane_uses_the_completed_turn_and_finishes_archiving_a_deleted_thread_pg() {
    for provider in ["claude", "codex"] {
        check_lane(provider, "REVIEW_DONE\n조건을 확인했습니다.").await;
    }
    for (provider, case) in [
        ("claude", "timeout"),
        ("codex", "timeout"),
        ("codex", "NO_REPLY"),
        ("codex", "deny"),
    ] {
        check_lane(provider, case).await;
    }
}

async fn check_lane(provider: &str, output: &str) {
    use crate::db::projects::events;
    use crate::db::session_transcripts::{PersistSessionTranscript, persist_turn_db};
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::services::agy_acp::{dialect::Dialect, relay::output::TurnOutput};
    use crate::services::chat::agy_delivery::TranscriptMetadata;

    let mut world = World::open().await;
    world.channels(json!({"codex":"4343"})).await;
    let _repo = world.repository();
    let head = world::git(world.tools.path().join("repo"), "rev-parse HEAD");
    world
        .shaped(
            "code",
            json!({"agent":"lab-agent","provider":provider}),
            |body| {
                body["pipeline"]["stages"]
                    .as_array_mut()
                    .unwrap()
                    .truncate(1);
            },
        )
        .await;
    let server = world.serve(SOON);
    let item = json!({"id":"audit","title":"검토","priority":"1","body":"변경된 조건을 확인하세요.",
        "input":{"lane":{"key":"audit","role":"review","provider":provider,"head":head}},
        "acceptance":[{"id":"done","text":"검토 결과를 받는다."}]});
    world.site.done("POST", "/projects/code/items", item).await;
    let first = world.turn().await;
    assert!(first.prompt.contains("변경된 조건을 확인하세요."));
    assert!(!first.prompt.contains("agentdesk project"));
    let id = first.origin.strip_prefix("project-run:").unwrap();
    let path = format!("/project-runs/{id}");
    let run = world.until(&path, "run", |r| r["state"] == "started").await;
    let early = json!({"token":run["evidence"]["token"],"report":{"status":"ok"}});
    world
        .site
        .send("POST", &format!("{path}/result"), early)
        .await
        .refused(409, "lane_turn");
    let more = json!({"run":id,"turn":first.origin,"seq":1,"lane":"send","text":"누락된 항목도 확인하세요."});
    world
        .site
        .done("POST", "/projects/code/items/audit/actions", more)
        .await;
    let db = world.site.pool.clone();
    let pool = &db;
    let finish = async |turn: &world::Turn, outcome: TerminalOutcome| {
        let receipt = TurnReceipt {
            turn_id: &turn.origin,
            channel_id: &turn.channel.to_string(),
            agent_id: Some("lab-agent"),
            provider: &turn.provider,
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[turn.origin.clone()],
            outcome,
            confirmed_at: Utc::now(),
        };
        record_turn_receipt(pool, &receipt).await.unwrap();
    };
    finish(&first, TerminalOutcome::Completed).await;
    let turn = world.turn().await;
    assert_eq!(turn.channel, first.channel);
    assert!(turn.prompt.contains("누락된 항목도 확인하세요."));
    assert!(!turn.prompt.contains("agentdesk project"));
    let timeout = output == "timeout";
    let denied = output == "deny";
    let save =
        async |turn: &world::Turn,
               body: &str,
               events: &[crate::db::session_transcripts::SessionTranscriptEvent]| {
            persist_turn_db(
                Some(pool),
                PersistSessionTranscript {
                    turn_id: &turn.origin,
                    session_key: None,
                    channel_id: Some(&turn.channel.to_string()),
                    provider: Some(&turn.provider),
                    agent_id: Some("lab-agent"),
                    user_message: &turn.prompt,
                    assistant_message: body,
                    events,
                    duration_ms: None,
                    turn_started_at_millis: None,
                },
            )
            .await
            .unwrap();
        };
    let expired = [crate::db::session_transcripts::SessionTranscriptEvent::permission_timeout()];
    let turn = if timeout {
        world
            .until(&path, "run", |r| r["evidence"]["turn_id"] == turn.origin)
            .await;
        let late =
            json!({"run":id,"turn":turn.origin,"seq":2,"lane":"send","text":"끊긴 뒤에 할 일"});
        world
            .site
            .done("POST", "/projects/code/items/audit/actions", late)
            .await;
        save(&turn, "", &expired).await;
        finish(&turn, TerminalOutcome::Failed).await;
        let next = world.turn().await;
        assert_eq!(next.channel, turn.channel);
        assert_ne!(next.origin, turn.origin);
        assert!(next.prompt.contains("답이 없어 거절됐다. 거절된 일은 하지 않고, 다른 방법이나 다른 도구로 돌려서도 하지 않는다. 남은 지시를 이어 하고, 못 한 것을 결과에 적는다"));
        assert_eq!(next.prompt.matches("끊긴 뒤에 할 일").count(), 1);
        next
    } else {
        turn
    };
    world.deleted.store(turn.channel, Ordering::SeqCst);
    let mut stream = TurnOutput::default();
    stream.dialect = Dialect::named(&turn.provider).unwrap();
    let chunk = |id: &str, text: &str| {
        json!({
            "sessionUpdate":"agent_message_chunk", "messageId":id,
            "content":{"type":"text","text":text}
        })
    };
    stream.observe_update_for_test(&chunk("progress", "확인 중입니다."));
    let (marker, rest) = output.split_at(3);
    stream.observe_update_for_test(&chunk("final", marker));
    stream.observe_update_for_test(&chunk("final", rest));
    stream.observe_update_for_test(&json!({
        "sessionUpdate":"tool_call", "toolCallId":"last", "kind":"read",
        "title":"Read", "status":"completed"
    }));
    let events = TranscriptMetadata::completed_events_for_test(&stream);
    let outcome = if timeout {
        save(&turn, "", &expired).await;
        TerminalOutcome::Failed
    } else if denied {
        TerminalOutcome::Cancelled
    } else {
        save(&turn, &stream.body, &events).await;
        TerminalOutcome::Completed
    };
    let archived = async || {
        events::list(pool, "code", Some("lane_archived"), 0)
            .await
            .unwrap()
    };
    assert!(archived().await.is_empty());
    finish(&turn, outcome).await;
    let done = world.until(&path, "run", |r| r["state"] == "settled").await;
    let failed = output == "NO_REPLY" || timeout || denied;
    if failed {
        let item = world.status("code", "audit", "failed").await;
        assert_eq!(item["status_reason"]["error"], done["evidence"]["error"]);
        assert_eq!(
            done["evidence"]["error"],
            if timeout {
                "권한 요청에 두 번째로 답이 없어 레인을 멈췄습니다."
            } else {
                "레인의 최종 답변이 없습니다."
            }
        );
    } else {
        assert_eq!(done["verdict"]["report"]["measures"]["lane_output"], output);
        assert_eq!(done["verdict"]["report"]["outputs"]["doc"], "REVIEW_DONE");
    }
    let once = async || match archived().await.len() {
        1 => Ok(()),
        n => Err(n.to_string()),
    };
    poll_within(once, WAIT_CAP, "deleted lane thread")
        .await
        .unwrap();
    drop(server);
    if failed {
        let lines = super::item_lines(&world).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("실패해 멈췄어요"), "{lines:?}");
    }
    assert!(world.quiet());
    world.site.close().await;
}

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
    changed["stages"][0]["run"] = headless();
    let save = json!({"definition": changed, "expected_revision": 1, "reason": "등록 도구"});
    world.site.done("PUT", path, save).await;
    world.add("code", "hidden", "초안").await;
    assert_eq!(world.steps("code", "hidden").await, PASSED);
    assert!(world.quiet());
    let calls = world.called("write-hidden", 1).await;
    let env = calls[0]["env"].as_array().unwrap();
    assert!(env.contains(&json!("USER")) && env.contains(&json!("LOGNAME")));
    let mut ours = env
        .iter()
        .filter(|name| name.as_str().unwrap().starts_with("AGENTDESK"));
    assert_eq!(ours.next(), None);
    world.close(server).await;
}

#[tokio::test]
async fn assignment_command_changes_only_the_company_and_runs_once_pg() {
    let world = World::open().await;
    let _repo = world.repository();
    world
        .channels(json!({"codex":"4343","antigravity":"4444"}))
        .await;
    let count = world.file("pick.calls", "");
    let script = world.file(
        "pick.py",
        r#"import os, sys, time
with open(sys.argv[1], "a") as out:
    out.write(" ".join(sys.argv[2:]) + "\n")
if sys.argv[-1].startswith("slow"):
    with open(sys.argv[1] + ".pids", "a") as out:
        out.write(str(os.getpid()) + "\n")
    time.sleep(30)
elif sys.argv[-1] == "unknown":
    print("not-a-provider")
elif sys.argv[-1] == "failed":
    print("agy")
    sys.exit(2)
elif sys.argv[-1] == "missing":
    print("codex gpt-6.3-astra xhigh")
elif sys.argv[-1] == "unfixed":
    print("agy gemini-4-carbon xhigh")
    print("ROUTE engine=agy why=unfixed")
elif sys.argv[-1] == "bad-token":
    print("agy -bad-model --bad-effort")
else:
    print("agy invented-model invented-effort")
    print("ROUTE engine=agy why=codex_off(limit)")
"#,
    );
    let mut config = (*world.site.config).clone();
    config.projects.pick_order_command = vec!["python3".into(), script, count.clone()];
    config.projects.max_agent_runs = 10;
    let ids = [
        "slow-a",
        "slow-b",
        "slow-c",
        "chosen",
        "unfixed",
        "bad-token",
        "unknown",
        "failed",
        "missing",
        "single",
    ];
    let candidate = thread();
    for (i, id) in ids.into_iter().enumerate() {
        world
            .shaped(id, candidate.clone(), |body| {
                body["project"]["umbrella_issue"] = json!(100 + i);
                if id == "single" {
                    return;
                }
                world::commits(body);
                let agent = &candidate["agent"];
                if id == "unfixed" {
                    body["pipeline"]["roles"]["writer"] = json!([
                        {"agent": agent, "provider": "claude"},
                        {"agent": agent, "provider": "antigravity"},
                    ]);
                    return;
                }
                body["pipeline"]["roles"]["writer"] = json!([
                    {"agent": agent, "provider": "claude", "model": format!("claude-{id}")},
                    {"agent": agent, "provider": "antigravity",
                     "model": format!("gemini-{id}"), "effort": "high"},
                ]);
            })
            .await;
        world.add(id, id, "초안").await;
    }
    let start = std::time::Instant::now();
    tick_engine(&world, Some(world.bots()))
        .tick(&config)
        .await
        .unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(12));
    fn exec(run: &Value) -> (Option<&str>, Option<&str>, Option<&str>) {
        (
            run["executor"]["provider"].as_str(),
            run["executor"]["model"].as_str(),
            run["executor"]["effort"].as_str(),
        )
    }
    fn fallback(id: &str, run: &Value) -> &'static str {
        let (c, g) = (format!("claude-{id}"), format!("gemini-{id}"));
        match exec(run) {
            (Some("claude"), Some(m), None) if m == c.as_str() => "Claude",
            (Some("antigravity"), Some(m), Some("high")) if m == g.as_str() => "Antigravity",
            other => panic!("unexpected fallback executor for {id}: {other:?}"),
        }
    }
    let mut agy = 0usize;
    for id in ids {
        let item = world.site.get(&format!("/projects/{id}/items/{id}")).await["item"].take();
        let runs = world.runs(&item).await;
        assert_eq!(runs.len(), 1, "{id}");
        let run = &runs[0];
        agy += usize::from(run["executor"]["provider"] == "antigravity");
        if id == "chosen" {
            assert_eq!(
                exec(run),
                (
                    Some("antigravity"),
                    Some("invented-model"),
                    Some("invented-effort")
                )
            );
            assert_eq!(
                run["evidence"]["assignment_reason"],
                "배정 규칙이 Antigravity를 골랐어요"
            );
            assert_eq!(
                run["evidence"]["pick_reason"],
                "ROUTE engine=agy why=codex_off(limit)"
            );
        } else if id == "unfixed" {
            assert_eq!(
                exec(run),
                (Some("antigravity"), Some("gemini-4-carbon"), Some("xhigh"))
            );
            assert_eq!(
                run["evidence"]["assignment_reason"],
                "배정 규칙이 Antigravity를 골랐어요"
            );
            assert_eq!(
                run["evidence"]["pick_reason"],
                "ROUTE engine=agy why=unfixed"
            );
        } else if id == "bad-token" {
            assert_eq!(
                exec(run),
                (Some("antigravity"), Some("gemini-bad-token"), Some("high"))
            );
            assert_eq!(
                run["evidence"]["assignment_reason"],
                "배정 규칙이 Antigravity를 골랐어요"
            );
        } else if id == "missing" {
            let actual = fallback(id, run);
            assert_eq!(
                run["evidence"]["assignment_reason"],
                format!("배정 규칙의 Codex가 후보에 없어 목록 순서대로 {actual}가 맡았어요")
            );
            assert!(run["evidence"]["pick_reason"].is_null());
        } else if id == "single" {
            assert_eq!(run["executor"]["provider"], "claude");
            assert!(run["evidence"]["assignment_reason"].is_null());
        } else {
            let actual = fallback(id, run);
            assert_eq!(
                run["evidence"]["assignment_reason"],
                format!("배정 규칙의 답이 없어 담당 목록 순서대로 {actual}가 맡았어요")
            );
            assert!(run["evidence"]["pick_reason"].is_null());
        }
    }
    assert!(agy > 3 && agy < ids.len() - 1, "{agy}");
    tick_engine(&world, Some(world.bots()))
        .tick(&config)
        .await
        .unwrap();
    let pids = std::fs::read_to_string(format!("{count}.pids")).unwrap();
    let pids = pids
        .lines()
        .map(|pid| pid.parse::<u32>().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(pids.len(), 3);
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert!(
        pids.into_iter()
            .all(|pid| !crate::services::process::process_is_alive(pid))
    );
    let mut calls = std::fs::read_to_string(count)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    calls.sort();
    assert_eq!(
        calls,
        [
            "impl 중 --key bad-token",
            "impl 중 --key chosen",
            "impl 중 --key failed",
            "impl 중 --key missing",
            "impl 중 --key slow-a",
            "impl 중 --key slow-b",
            "impl 중 --key slow-c",
            "impl 중 --key unfixed",
            "impl 중 --key unknown"
        ]
    );
    world.site.close().await;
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
    world.channels(json!({"antigravity":"4444"})).await;
    world.add("codex", "unchanneled", "초안").await;
    let waiting = world.waits("codex", "unchanneled", "no_candidate").await;
    assert!(world.runs(&waiting).await.is_empty());
    let offered = world.site.get("/projects/codex/pipeline").await;
    assert!(
        offered["options"]["roles"][0]["models"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["by"]["provider"] != "codex")
    );
    world
        .channels(json!({"codex":"4343","antigravity":"4444"}))
        .await;
    let turn = world.turn().await;
    assert_eq!((&*turn.provider, turn.parent), ("codex", 4343));
    world.write(&turn).await;
    assert_eq!(world.steps("codex", "unchanneled").await, PASSED);
    ready_input_worker(&world.site.pool, world.node, "codex").await;
    sqlx::query("UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,'{execution_readiness,providers,codex,credential_profiles,default}','false') WHERE instance_id=$1")
        .bind(world.node).execute(&world.site.pool).await.unwrap();
    world.add("codex", "logged-out", "초안").await;
    let waiting = world.waits("codex", "logged-out", "provider_login").await;
    assert!(world.runs(&waiting).await.is_empty());
    ready_input_worker(&world.site.pool, world.node, "codex").await;
    let turn = world.turn().await;
    assert_eq!((&*turn.provider, turn.parent), ("codex", 4343));
    world.write(&turn).await;
    assert_eq!(world.steps("codex", "logged-out").await, PASSED);
    world.close(server).await;
}

#[tokio::test]
async fn stages_offer_keep_and_run_their_own_agents_to_the_end_pg() {
    let mut world = World::with(|source| {
        source["agents"] = json!([
            {"id":"desk","name":"Desk","kind":"secretary"},
            {"id":"family","name":"Family"}
        ]);
        source["secretary_channels"] = json!(["4646"]);
    })
    .await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('judge', 'Judge', 'codex', '4545'), ('desk', 'Desk', 'claude', '4747'),
                ('family', 'Family', 'claude', '4646'), ('words', 'Words', 'claude', 'planning')",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    world
        .shaped("code", thread(), |body| {
            world::commits(body);
            let pipeline = &mut body["pipeline"];
            pipeline["roles"]["reviewer"] = json!([{"agent": "judge", "provider": "codex"}]);
            let stages = pipeline["stages"].as_array_mut().unwrap();
            stages.truncate(3);
            stages[1] = json!({
                "id": "check", "name": "검증", "judges": "make", "criteria": "acceptance",
                "run": {"agent": "reviewer", "brief": "검사한다"}});
            stages[2]["run"] = json!({"agent": "writer", "brief": "정리한다"});
        })
        .await;

    let path = "/projects/code/pipeline";
    let shown = world.site.get(path).await;
    let mut definition = shown["pipeline"]["definition"].clone();
    let asked = json!({"workspace_id": "lab", "definition": definition});
    let drafted = world.site.done("POST", "/projects/pipeline/options", asked);
    for options in [&shown["options"], &drafted.await] {
        for role in options["roles"].as_array().unwrap() {
            let models = role["models"].as_array().unwrap().iter();
            let plain = models.filter(|by| by["by"]["model"].is_null());
            let plain: Vec<_> = plain.map(|by| by["value"].as_str().unwrap()).collect();
            assert_eq!(
                plain,
                ["judge/codex//", "lab-agent/claude//", "loose/claude//"],
                "{}",
                role["value"]
            );
        }
    }
    let pick = |role: &str, agent: &str| {
        let mut roles = shown["options"]["roles"].as_array().unwrap().iter();
        let role = roles.find(|by| by["value"] == role).unwrap();
        let mut models = role["models"].as_array().unwrap().iter();
        models.find(|by| by["by"]["agent"] == agent).unwrap()["by"].clone()
    };
    definition["roles"] = json!({"writer": [pick("writer", "lab-agent")]});
    for (index, role, agent) in [(1, "reviewer", "judge"), (2, "writer", "loose")] {
        definition["stages"][index]["run"]["candidates"] = json!([pick(role, agent)]);
    }
    let save = json!({"definition": definition, "expected_revision": 1, "reason": "담당 교체"});
    world.site.done("PUT", path, save).await;
    let mut shown = world.site.get(path).await;
    assert_eq!(shown["pipeline"]["definition"].take(), definition);
    let roles = shown["options"]["roles"].as_array().unwrap().iter();
    let roles: Vec<_> = roles.map(|by| by["value"].as_str().unwrap()).collect();
    assert_eq!(roles, ["writer", "reviewer"]);

    let repo = world.repository();
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let marks = |pass: bool| {
        let mark = json!({"id": "done", "pass": pass, "reason": "제목이 빠졌습니다"});
        json!({"status": "ok", "criteria": [mark]})
    };
    for (stage, parent, told, report) in [
        ("make", 4242, "", json!({"text": "첫 초안"})),
        ("check", 4545, "첫 초안", marks(false)),
        (
            "make",
            4242,
            "제목이 빠졌습니다",
            json!({"text": "고친 초안"}),
        ),
        ("check", 4545, "고친 초안", marks(true)),
        ("land", 4343, "고친 초안", json!({"text": "정리"})),
    ] {
        let turn = world.turn().await;
        let work = world.work(&turn).await;
        assert_eq!((&work["stage"]["id"], turn.parent), (&json!(stage), parent));
        let given = match stage {
            "make" => reasons(&work).join(" "),
            _ => work["inputs"].to_string(),
        };
        assert!(given.contains(told), "{stage}: {work}");
        let report = match stage {
            "make" => {
                let tree = turn.session.as_ref().unwrap().cwd.as_ref().unwrap();
                let commit = world::git(tree, "rev-parse HEAD");
                json!({"status": "ok", "outputs": {"doc": report, "commit": commit}})
            }
            "land" => json!({"status": "ok", "outputs": {"main": report}}),
            _ => report,
        };
        world.report(&turn, report).await;
    }
    assert_eq!(
        world.steps("code", "fix").await,
        [
            "make rejected",
            "check failed",
            "make passed",
            "check passed",
            "land passed"
        ]
    );
    world
        .channels(json!({"codex": "4848", "antigravity": "4444"}))
        .await;
    for (provider, parent, model, effort) in [
        ("claude", 4242, "claude-opus-5-6", "max"),
        ("codex", 4848, "gpt-6.3-astra", "high"),
        ("antigravity", 4444, "gemini-pro", "low"),
    ] {
        let judge = json!({"agent": "lab-agent", "provider": provider,
            "model": model, "effort": effort});
        let mut body = world::draft(provider, json!({"agent": "judge", "provider": "codex"}));
        body["pipeline"]["roles"]["verifier"] = json!([judge]);
        let stages = &mut body["pipeline"]["stages"];
        stages[3] = json!({
            "id": "verify", "name": "검증", "judges": "land", "needs": ["make"],
            "criteria": "acceptance", "on_fail": "make",
            "run": {"agent": "verifier", "brief": "머지한 커밋을 확인한다"}});
        let refused = world.site.send("POST", "/projects", body.clone()).await;
        let refused = refused.refused(422, "pipeline_invalid");
        let problem = &refused["context"]["problems"][0];
        assert_eq!(problem["at"], "roles.verifier[0]");
        assert_eq!(problem["code"], "model_needs_code_stage");
        body["pipeline"]["stages"][2]["outputs"]["main_commit"] = json!("commit");
        world.site.done("POST", "/projects", body).await;
        let path = format!("/projects/{provider}/pipeline");
        let shown = world.site.get(&path).await;
        let roles = shown["options"]["roles"].as_array().unwrap();
        for (role, sized) in [("writer", false), ("verifier", true)] {
            let role = roles.iter().find(|by| by["value"] == role).unwrap();
            let mut models = role["models"].as_array().unwrap().iter();
            assert_eq!(models.any(|by| !by["by"]["model"].is_null()), sized);
        }
        let landed = json!({"status": "ok", "outputs": {
            "main": {"text": "초안"}, "main_commit": "a".repeat(40)}});
        world.answers(&format!("land-{provider}"), &landed);
        world.add(provider, provider, "초안").await;
        let made = world.turn().await;
        assert_eq!(made.parent, 4545);
        let report = json!({"status": "ok", "outputs": {"doc": {"text": "초안"}}});
        world.report(&made, report).await;
        let turn = world.turn().await;
        assert_eq!((&*turn.provider, turn.parent), (provider, parent));
        assert_eq!(
            world.work(&turn).await["inputs"]["land"]["main_commit"]["hash"],
            "a".repeat(40)
        );
        let launched = turn.session.as_ref().unwrap();
        let defaults = (Some("other".into()), Some("medium".into()));
        assert_eq!(
            launched.launch_settings(defaults),
            (Some(model.into()), Some(effort.into()))
        );
        world.report(&turn, marks(true)).await;
        assert_eq!(world.steps(provider, provider).await, PASSED);
    }
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn saving_names_the_stage_and_agent_that_cannot_take_work_pg() {
    let world = World::open().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('words', 'Words', 'claude', 'planning')",
    )
    .execute(&world.site.pool)
    .await
    .unwrap();
    world.project("code", thread()).await;
    let path = "/projects/code/pipeline";
    let definition = world.site.get(path).await["pipeline"]["definition"].take();
    for (agent, provider, why) in [
        ("mute", "claude", "이 AI의 채널이 없어요"),
        ("loose", "codex", "이 AI의 채널이 없어요"),
        ("words", "claude", "담당 채널이 없어요"),
        ("loose", "nothing", "쓸 수 없는 AI예요"),
        ("absent", "claude", "등록한 에이전트가 아니에요"),
    ] {
        let picked = json!([{"agent": agent, "provider": provider}]);
        let mut shared = definition.clone();
        shared["roles"]["writer"] = picked.clone();
        let mut own = definition.clone();
        own["stages"][0]["run"]["candidates"] = picked;
        let mut made = super::world::draft("other", thread());
        made["pipeline"] = shared.clone();
        let save = |by: Value| json!({"definition": by, "expected_revision": 1, "reason": "교체"});
        for (method, path, body, at) in [
            ("PUT", path, save(shared), "roles.writer[0]"),
            ("POST", "/projects", made, "roles.writer[0]"),
            ("PUT", path, save(own), "stages.make.run.candidates[0]"),
        ] {
            let refused = world.site.send(method, path, body).await;
            let refused = refused.refused(422, "pipeline_invalid");
            let [problem] = &refused["context"]["problems"].as_array().unwrap()[..] else {
                panic!("{refused}")
            };
            assert_eq!(problem["at"], at);
            assert_eq!(problem["code"], "unknown_name");
            let detail = problem["detail"].as_str().unwrap();
            for part in ["구현 단계", &format!("{agent}/{provider}"), why] {
                assert!(detail.contains(part), "{detail}");
            }
        }
    }
    let kept = world.site.get(path).await["pipeline"].take();
    assert_eq!(
        (&kept["revision"], &kept["definition"]),
        (&json!(1), &definition)
    );
    world.site.close().await;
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
    let card = world.site.get("/projects/code/items/first").await;
    assert_eq!(card["item"]["phases"][0]["kind"], "retry_after", "{card}");
    let pending = card["item"]["pending"]["text"].as_str().unwrap_or_default();
    assert!(
        pending.contains("시작하지 못했어요") && pending.contains("Missing Permissions"),
        "{card}"
    );

    let path = "/projects/code/items/then";
    let revision = world.site.get(path).await["item"]["revision"].take();
    let after = json!({"expected_revision": revision, "depends_on": ["first"],"required_results":{"first":"초안"}});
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
async fn a_project_stop_disconnects_a_session_that_never_started_pg() {
    stop_with_session(false, "here").await;
}

#[tokio::test]
async fn a_project_stop_disconnects_a_turn_confirmed_gone_on_its_worker_pg() {
    stop_with_session(true, "here").await;
}

#[tokio::test]
async fn a_project_stop_waits_for_an_unreachable_worker_pg() {
    stop_with_session(true, "unreachable").await;
}

async fn stop_with_session(started: bool, owner: &str) {
    use crate::domain::{ids::ChannelId, provider::ProviderKind};
    use crate::services::chat::{host_teardown_gate::test_support as host, mailbox_finish_turn};
    let mut world = World::with_sessions().await;
    world.held.send_replace(true);
    world.project("code", thread()).await;
    world.add("code", "fix", "초안").await;
    let server = world.serve(SOON);
    let run = world
        .until("/project-runs", "runs", |runs| {
            runs[0]["state"] == "consumed" && runs[0]["evidence"]["thread_id"].is_string()
        })
        .await[0]
        .take();
    let thread = run["evidence"]["thread_id"].as_str().unwrap();
    let channel = ChannelId::new(thread.parse().unwrap());
    let site = &world.site;
    let registry = site.state.health_registry.as_ref().unwrap();
    let provider = ProviderKind::Claude;
    let shared = registry
        .shared_for_provider_on_channel(&provider, ChannelId::new(4242))
        .await
        .unwrap();
    let key = host::channel_key(&shared, &format!("AgentDesk-claude-4242-t{thread}"));
    let mut hook = json!({"session_key":key, "instance_id":owner, "name":"4242",
        "provider":"claude", "channel_id":thread, "thread_channel_id":thread,
        "identity_kind":"discord_channel", "discord_token_hash":shared.token_hash, "status":"idle"});
    if started {
        let token = host::nameless_turn(&shared, channel).await;
        hook["status"] = json!("turn_active");
        hook["turn_start_nonce"] = json!(token.turn_nonce().unwrap());
    }
    let webhook = "/dispatched-sessions/webhook";
    site.done("POST", webhook, hook.clone()).await;
    let path = "/projects/code";
    assert_eq!(site.get(path).await["project"]["controls"]["sessions"], 1);
    if started {
        mailbox_finish_turn(&shared, &provider, channel).await;
        assert!(!host::mailbox_turn_active(&shared, channel).await);
    }
    site.done(
        "POST",
        "/projects/code/stop",
        json!({"mode":"immediate","reason":"점검"}),
    )
    .await;
    world.held.send_replace(false);
    let path_run = format!("/project-runs/{}", run["id"].as_str().unwrap());
    world
        .until(&path_run, "run", |run| run["outcome"] == "cancelled")
        .await;
    if owner != world.node {
        let still_waiting = async || {
            let waiting = site.get(path).await["project"].take();
            assert_eq!(waiting["control"], "stopping");
            assert_eq!(waiting["controls"]["sessions"], 1);
            assert_eq!(waiting["controls"]["can_resume"], false);
            assert_eq!(waiting["controls"]["edit_denied"], "project_stopping");
        };
        still_waiting().await;
        assert!(site.get(path).await["project"]["controls"]["waiting_reason"].is_null());
        sqlx::query("UPDATE project_events SET created_at=now()-interval '11 minutes' WHERE project_id='code' AND kind='project_stopping'")
            .execute(&site.pool).await.unwrap();
        assert_eq!(
            site.get(path).await["project"]["controls"]["waiting_reason"],
            "세션이 끝났는지 확인하지 못했어요"
        );
        world.project("other", headless()).await;
        world.add("other", "probe", "초안").await;
        assert_eq!(world.steps("other", "probe").await, PASSED);
        still_waiting().await;
        hook["instance_id"] = json!(world.node);
        site.done("POST", webhook, hook).await;
    }
    let stopped = world
        .until(path, "project", |project| project["control"] == "stopped")
        .await;
    assert!(stopped["controls"]["waiting_reason"].is_null());
    assert_eq!(stopped["controls"]["sessions"], 0);
    assert_eq!(stopped["controls"]["can_resume"], true);
    assert!(stopped["controls"]["edit_denied"].is_null());
    assert!(world.quiet());
    world
        .site
        .done("POST", "/projects/code/resume", json!({"reason":"재개"}))
        .await;
    world.close(server).await;
}

#[tokio::test]
async fn a_project_stopped_before_a_turn_begins_starts_it_once_after_resuming_pg() {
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
    let stop = json!({"mode": "immediate", "reason": "점검"});
    world.site.done("POST", "/projects/code/stop", stop).await;
    world.held.send_replace(false);
    let path = format!("/project-runs/{}", run["id"].as_str().unwrap());
    let ended = |run: &Value| run["outcome"] == "cancelled";
    world.until(&path, "run", ended).await;
    assert!(world.quiet());

    let stopped = |project: &Value| project["control"] == "stopped";
    world.until("/projects/code", "project", stopped).await;
    let why = json!({"reason": "재개"});
    world.site.done("POST", "/projects/code/resume", why).await;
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
        agent_ports: crate::server::worker_registry::project_agent_ports(),
        close_decision: crate::services::chat::decisions::project::conclude,
        post_goal: crate::services::chat::decisions::project::POST_GOAL,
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
    world.called("write-fix", 1).await;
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
    world.called("land-fix", 1).await;
    world.close(server).await;
}

async fn tool_ended(log: &std::path::Path) {
    let freed = async || {
        let log = std::fs::File::open(log).unwrap();
        log.try_lock().map_err(|error| error.to_string())
    };
    poll_within(freed, WAIT_CAP, "the end of the tool")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_tool_that_outlives_its_server_answers_once_pg() {
    let world = World::open().await;
    let runs = world.runner().dir.clone();
    world.project("code", headless()).await;
    for (case, times, outcome, recalled) in [
        ("running", 1, "passed", None),
        ("finished", 1, "passed", None),
        ("cut", 2, "passed", Some("못 읽음")),
        ("silent", 2, "passed", Some("results가 없습니다")),
        ("huge", 2, "errored", Some("못 읽음")),
        ("late", 1, "errored", None),
        ("polled", 2, "passed", None),
        ("cancelled", 1, "cancelled", None),
    ] {
        let (land, hold) = (format!("land-{case}"), format!("land-{case}.hold"));
        let landing = async || {
            let path = format!("/projects/code/items/{case}");
            let mut runs = world.runs(&world.site.get(&path).await["item"]).await;
            runs.retain(|run| run["stage_id"] == "land");
            assert_eq!(runs.len(), 1, "{case}");
            runs.remove(0)
        };
        let mut server = world.serve(SOON);
        if case == "polled" {
            let later = json!({"status": "pending", "check_after_s": 3600, "handle": "merging"});
            world.answers(&land, &later);
        } else {
            world.flag(&hold);
        }
        if case == "huge" {
            let main = "a".repeat(5 * 1024 * 1024);
            world.answers(&land, &json!({"status": "ok", "outputs": {"main": main}}));
        }
        world.add("code", case, "초안").await;
        world.called(&land, 1).await;
        let id = landing().await["id"].as_str().unwrap().to_owned();
        let path = format!("/project-runs/{id}");
        if case == "polled" {
            let waits = |run: &Value| !run["check_after"].is_null();
            let run = world.until(&path, "run", waits).await;
            drop(server);
            world.flag(&hold);
            world.lift(&format!("{land}.answer"));
            let due = "UPDATE stage_runs SET check_after = NOW() WHERE id = $1";
            world.sql(due, &run).await;
            server = world.serve(SOON);
            world.called(&land, 2).await;
        }
        drop(server);
        if case == "running" {
            server = world.serve(SOON);
            world.add("code", "probe", "초안").await;
            assert_eq!(world.steps("code", "probe").await, PASSED);
            world.called(&land, 1).await;
            world.lift(&hold);
        } else if case == "cancelled" {
            server = world.serve(SOON);
            let cancel = json!({"action": "cancel", "reason": "취소"});
            let actions = format!("/projects/code/items/{case}/actions");
            world.site.done("POST", &actions, cancel).await;
            let marked = |run: &Value| run["evidence"]["cancel"] == true;
            world.until(&path, "run", marked).await;
            world.lift(&hold);
        } else {
            world.lift(&hold);
            tool_ended(&runs.join(format!("{id}.log"))).await;
            let answer = runs.join(format!("{id}.out"));
            match case {
                "cut" => {
                    let answer = std::fs::File::options().write(true).open(answer).unwrap();
                    let size = answer.metadata().unwrap().len();
                    answer.set_len(size - 1).unwrap();
                }
                "silent" => std::fs::write(answer, "[]").unwrap(),
                "late" => {
                    let early = "UPDATE stage_runs SET evidence = jsonb_set(evidence,
                         '{tool_called_at}', to_jsonb(NOW() - INTERVAL '11 minutes')) WHERE id = $1";
                    world.sql(early, &landing().await).await;
                }
                _ => {}
            }
            server = world.serve(SOON);
        }
        let run = world
            .until(&path, "run", |run| run["outcome"].is_string())
            .await;
        assert_eq!(run["outcome"], outcome, "{case}: {run}");
        let why = run["evidence"]["error"].as_str().unwrap_or_default();
        assert_eq!(why.contains("10분 안에"), case == "late", "{case}: {why}");
        if outcome == "passed" {
            assert_eq!(world.steps("code", case).await, PASSED);
        }
        let calls = world.called(&land, times).await;
        let resumed: Vec<_> = calls.iter().map(|by| &by["runs"][0]["resume"]).collect();
        assert_eq!(resumed, [&json!(false), &json!(true)][..times], "{case}");
        let noted = run["evidence"]["recalled"].as_str();
        assert_eq!(noted.is_some(), recalled.is_some(), "{case}: {run}");
        let noted = noted.unwrap_or_default();
        assert!(
            noted.contains(recalled.unwrap_or_default()),
            "{case}: {noted}"
        );
        drop(server);
    }
    world.site.close().await;
}

#[tokio::test]
async fn a_batch_that_outlives_its_server_answers_each_item_once_pg() {
    let world = World::open().await;
    let together = |body: &mut Value| body["pipeline"]["stages"][2]["run"]["tool"] = json!("ship");
    for (case, received) in [("whole", false), ("partly", true)] {
        let server = world.serve(SOON);
        world.shaped(case, headless(), together).await;
        let ids = ["first", "second"].map(|id| format!("{case}-{id}"));
        let hold = format!("ship-{}.hold", ids[0]);
        world.flag(&hold);
        for id in &ids {
            world.add(case, id, "초안").await;
        }
        world.called(&format!("ship-{}", ids[0]), 1).await;
        drop(server);
        let path = format!("/projects/{case}/items/{}", ids[1]);
        let run = world
            .runs(&world.site.get(&path).await["item"])
            .await
            .pop()
            .unwrap();
        world.lift(&hold);
        let batch = run["batch_id"].as_str().unwrap();
        tool_ended(&world.runner().dir.join(format!("{batch}.log"))).await;
        if received {
            let taken =
                "UPDATE stage_runs SET evidence = evidence - 'tool_called_at' WHERE id = $1";
            world.sql(taken, &run).await;
        }
        let server = world.serve(SOON);
        for (id, times) in ids.iter().zip([1, 1 + usize::from(received)]) {
            assert_eq!(world.steps(case, id).await, PASSED);
            world.called(&format!("ship-{id}"), times).await;
        }
        drop(server);
    }
    world.site.close().await;
}

fn claude() -> Value {
    json!({"agent": "lab-agent", "provider": "claude", "model": "claude-opus-5-6", "effort": "max"})
}

#[cfg(target_os = "linux")]
async fn wake_worker(world: &World) {
    let engine = tick_engine(world, Some(world.bots()));
    run_worker_until(world, engine, std::future::ready(())).await;
}

#[cfg(target_os = "linux")]
async fn run_worker_until(world: &World, engine: Engine, after_delivery: impl Future<Output = ()>) {
    use futures::stream;
    let (done, received) = tokio::sync::oneshot::channel();
    let wake = stream::once(async move {
        let _ = done.send(());
        std::future::pending::<()>().await
    });
    let work = crate::services::project_engine::planner::runner_loop(
        world.runner(),
        engine,
        (stream::pending(), wake),
        SOON,
    );
    tokio::select! {
        _ = work => unreachable!(),
        () = async {
            received.await.unwrap();
            after_delivery.await;
        } => {}
    }
}

#[cfg(target_os = "linux")]
async fn remote_stage(provider: &str, parent: u64) -> (World, Config) {
    let node = "worker";
    let world = World::with(|s| s["workspaces"]["lab"]["nodes"] = json!([node])).await;
    assigned_stage(world, provider, parent, node).await
}

#[cfg(target_os = "linux")]
async fn assigned_stage(
    mut world: World,
    provider: &str,
    parent: u64,
    node: &'static str,
) -> (World, Config) {
    use crate::services::cluster::node_registry::register_boot_for_tests;
    world
        .channels(json!({"codex":"4343", "antigravity":"4444"}))
        .await;
    world
        .project("remote", json!({"agent":"lab-agent","provider":provider}))
        .await;
    world.add("remote", "design", "초안").await;
    let mut config = (*world.site.config).clone();
    let binding: Config = serde_json::from_value(json!({
        "server": {},
        "cluster": {"enabled": true, "role": "runner", "runtime_profile": "runner",
            "instance_id": node, "gateway_preferred_instance_id": "gateway",
            "intake_routing": {"enabled": true, "mode": "enforce"}},
        "agents": [{"id":"lab-agent","name":"Lab","channels":{(provider):{"id":parent.to_string(),"thread_inherit":true,"workspace":world.tools.path()}}}],
        "tui_o": {"turn": {"all_owned": true}, "writer": {"late_adopt": true}}
    })).unwrap();
    config.cluster = binding.cluster;
    config.agents = binding.agents;
    config.agy_acp.enabled = provider == "antigravity";
    config.tui_o = binding.tui_o;
    install(config.clone());

    register_boot_for_tests(
        &world.site.pool,
        &config,
        crate::config::ClusterRole::Runner,
    )
    .await
    .unwrap();
    let leader = tick_engine(&world, Some(world.bots()));
    leader.tick(&config).await.unwrap();
    leader.tick(&config).await.unwrap();
    assert!(world.quiet());
    world.node = node;
    (world, config)
}

#[cfg(target_os = "linux")]
async fn deliver_final_reply(
    child: u64,
    scope: &crate::services::cluster::intake_router_hook::owner_record::output::Scope,
    source: Option<&crate::services::cluster::intake_router_hook::owner_record::output::Origin>,
) {
    use crate::services::chat::{
        agy_delivery as agy, outbound::answer_port::GatewayPort, test_fixtures::recorder::Recorder,
    };
    use crate::services::tui_o::{
        cutover,
        shadow::ShadowProvider,
        writer::{
            deliver::{ChannelWriter, Step},
            pieces::Derived,
            test_support::{Harness, piece},
        },
    };
    use std::sync::Arc;

    let text = "마무리 답변";
    let recorder = Recorder::start_with(Arc::new(move |_, _| {
        Some(json!({
            "id":"900001", "channel_id":child.to_string(), "content":text,
            "author":{"id":"1","username":"t","discriminator":"0001","avatar":null},
            "timestamp":"2026-10-02T00:00:00+00:00", "edited_timestamp":null,
            "tts":false, "mention_everyone":false, "mentions":[], "mention_roles":[],
            "attachments":[], "embeds":[], "pinned":false, "type":0
        }))
    }))
    .await;
    let port = GatewayPort::new(recorder.http.clone(), 1).with_owner_scope(scope.clone());
    if let Some(source) = source {
        use crate::services::tui_o::writer::{DiscordPort, PostOutcome};
        assert!(matches!(
            port.post_origin(child, text.into(), Some(source.seal(text)))
                .await,
            PostOutcome::Created(_)
        ));
    } else if scope.provider == "antigravity" {
        let body = agy::Piece {
            title: None,
            attachment: None,
            source: 0..text.len(),
            payload: text.into(),
            nonce: "final".into(),
            payload_hash: agy::hash(text),
            output_origin: scope.stamp_for(child),
            reply_to: None,
        };
        assert!(matches!(
            agy::Transport::post(&port, child, &body).await,
            agy::Post::Created(_)
        ));
    } else {
        let h = Harness::build_channel(child, |_| Vec::new());
        let boot = cutover::boot_snapshot().unwrap();
        let gate = boot
            .execution_for(child, &scope.provider)
            .unwrap()
            .permit
            .unwrap()
            .gate();
        let mut writer = ChannelWriter::new(h.channel(), gate, Arc::new(port), h.lease, h.alarms);
        let Derived::Piece(mut body) = piece("final", text) else {
            unreachable!()
        };
        body.unit_key.channel_id = child;
        body.unit_key.provider = ShadowProvider::parse(&scope.provider).unwrap();
        assert_eq!(writer.deliver(&Derived::Piece(body)).await, Step::Done);
    }
    let posted = recorder.take();
    assert_eq!(posted.len(), 1);
    assert!(posted[0].contains(text) && posted[0].contains(&format!("/{child}/messages")));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cleared_merged_input_releases_the_project_thread_for_the_next_run_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::{
        self, agy_delivery::projection::execution_of, queue::waiting_inputs,
    };
    use crate::services::cluster::intake_router_hook::owner_record::{custody, output};
    use crate::services::session_host::thread_host::recorded_seat;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    use crate::services::turn_orchestrator::test_support::queue_item;
    use poise::serenity_prelude::Http;

    let (mut world, config) = remote_stage("claude", 4242).await;
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let first_boot = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    wake_worker(&world).await;
    let turn = world.try_turn().unwrap();
    let child = turn.channel;
    let (node, generation) = execution_of(child, &turn.provider).unwrap();
    let pool = &world.site.pool;
    let channel = child.to_string();
    let ids = [940000007438101, 940000007438102, 940000007438103];
    let mut input = output::tests::payload(&channel, &ids[1].to_string(), "gateway");
    input.agent_id = "lab-agent".into();
    input.user_text = "b".into();
    let request = custody::StageRequest {
        payload: &input,
        home_revision: 0,
        wait_generation: Some(generation),
        grace_seconds: 0,
    };
    let delivery = custody::stage(pool, request).await.unwrap();
    let expected = Some((node.as_str(), generation));
    assert!(
        custody::promote(
            pool,
            delivery,
            &node,
            expected,
            custody::SwitchReadiness::Wait
        )
        .await
        .unwrap()
    );
    let shared = chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Claude;
    let mailbox = shared.mailbox(child.into());
    mailbox
        .v2_ensure_channel(&shared.queue_persistence_context(&provider), child.into())
        .await
        .unwrap();
    let mut item = queue_item(child, ids[0], 100, 1, "a\nb\nc");
    item.source_message_ids = ids.to_vec();
    item.source_text_segments = serde_json::from_value(json!([
        {"message_id":ids[0],"text":"a"}, {"message_id":ids[1],"text":"b"}, {"message_id":ids[2],"text":"c"}
    ])).unwrap();
    mailbox
        .v2_admit_ticket(item, "merged".into())
        .await
        .unwrap();
    drop(mailbox);
    drop(shared);
    drop(first_boot);
    let root = crate::config::runtime_root().unwrap();
    let _restart = cutover::test_override::force_boot(
        BootChannels::reboot_from_store_for_test(&config, &root).unwrap(),
    );
    chat::recovery::boot::owner_execution::prepare(&provider, Some(pool)).await;
    let shared = chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    chat::recovery::boot::queued::restore_queued_work(&shared, &provider).await;
    assert_eq!(
        execution_of(child, &turn.provider),
        Some((node.clone(), generation))
    );
    let io = chat::outbound::channel::turn_io(&world.discord.http);
    let parent = chat::session_runtime::read_thread_parent(&io, child.into())
        .await
        .unwrap()
        .unwrap();
    assert!(recorded_seat(child, parent.get(), &turn.provider).is_some());
    let mailbox = shared.mailbox(child.into());
    assert_eq!(
        waiting_inputs::list_waiting_inputs(&mailbox)
            .await
            .unwrap()
            .len(),
        1
    );
    let io = chat::outbound::channel::turn_io(&Arc::new(Http::new("")));
    let report =
        chat::actions::clear_channel_session_state(io, &shared, &provider, child.into(), "/clear")
            .await
            .unwrap();
    assert!(report.failed.is_empty(), "{report:?}");
    assert_eq!(
        report.discarded.unwrap(),
        ids.into_iter().map(Into::into).collect()
    );
    assert!(
        waiting_inputs::list_waiting_inputs(&mailbox)
            .await
            .unwrap()
            .is_empty()
    );
    world.write(&turn).await;
    world.leave(&turn).await;
    let status: String = sqlx::query_scalar(
        "SELECT status FROM intake_session_owners WHERE raw_channel_id=$1 AND generation=$2",
    )
    .bind(&channel)
    .bind(generation)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(status, "released", "비운 글 때문에 스레드를 붙들면 안 된다");

    let redo = json!({"action":"redo","stage":"make","key":"","reason":"추가 수정"});
    world
        .site
        .done("POST", "/projects/remote/items/design/actions", redo)
        .await;
    let leader = Engine {
        node: "here".into(),
        ..tick_engine(&world, Some(world.bots()))
    };
    leader.tick(&config).await.unwrap();
    leader.tick(&config).await.unwrap();
    wake_worker(&world).await;
    let next = world.try_turn().unwrap();
    assert_ne!(next.run(), turn.run());
    assert_eq!(next.channel, child);
    let (worker, next_generation) = execution_of(child, &next.provider).unwrap();
    assert_eq!(worker, node);
    assert!(next_generation > generation);
    assert!(world.quiet());
    world.site.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn assigned_project_thread_starts_once_and_replies_on_its_worker_pg() {
    use crate::domain::{ids::ChannelId, provider::ProviderKind};
    use crate::services::chat::agy_delivery::projection::execution_of;
    use crate::services::chat::recovery::boot::owner_execution;
    use crate::services::chat::{outbound::channel::turn_io, session_runtime::read_thread_parent};
    use crate::services::cluster::intake_router_hook::owner_record::output;
    use crate::services::session_host::thread_host::{RecordedSeat, recorded_seat};
    use crate::services::tui_o::{
        channel_policy::BootChannels,
        cutover::{self, intake_route},
    };

    for (provider, parent, reassign) in [
        ("claude", 4242, false),
        ("codex", 4343, false),
        ("antigravity", 4444, false),
        ("codex", 4343, true),
    ] {
        let (mut world, config) = remote_stage(provider, parent).await;
        let node = world.node;
        let _agy = (provider == "antigravity")
            .then(crate::services::agy_acp::relay::steering_tests::enable);
        let _hosts = crate::config::session_hosts::force_config_for_test(&config);
        let boot = || cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let first = boot();
        let home = || intake_route::configured_home(provider, parent);
        let original = home();
        assert_eq!(original, Some((parent, "gateway".to_owned(), false)));
        wake_worker(&world).await;
        wake_worker(&world).await;
        let mut turn = world.try_turn().unwrap();
        assert!(world.quiet());
        assert_eq!(turn.session.as_ref().unwrap().node_id, node);
        let child = turn.channel;
        let target = world
            .bots()
            .input_target(provider, parent, true)
            .await
            .unwrap();
        let sibling = target.open_thread(parent, "다른 일감").await.unwrap();
        let io = turn_io(&world.discord.http);
        let check = async |id| read_thread_parent(&io, ChannelId::new(id)).await.unwrap();
        assert_eq!(check(sibling).await, Some(ChannelId::new(parent)));
        assert!(execution_of(sibling, provider).is_none());
        assert_eq!(intake_route::configured_home(provider, sibling), original);
        assert_eq!(home(), original);
        assert_eq!(
            intake_route::route(&turn.provider, child),
            intake_route::IntakeRoute::Gateway
        );
        assert!(matches!(
            recorded_seat(child, turn.parent, provider),
            Some(RecordedSeat::Direct)
        ));
        {
            let _core = crate::config::session_hosts::force_for_test(Some(node), &[(parent, node)]);
            assert!(
                matches!(recorded_seat(child, parent, provider), Some(RecordedSeat::Core(core)) if core.execution_node == node)
            );
        }
        let scope = output::Scope {
            pool: world.site.pool.clone(),
            provider: turn.provider.clone(),
            execution: execution_of(child, provider),
        };
        assert_eq!(scope.execution.as_ref().unwrap().0, node);
        let origin = scope.execution_origin(child).unwrap();
        origin.start_prompt(&scope.pool).await.unwrap();
        let stamp = origin.seal("answer");
        let ordinary = output::Scope {
            execution: None,
            ..scope.clone()
        };
        assert!(matches!(
            output::acquire(Some(&ordinary), &child.to_string(), "answer", None).await,
            Err(output::AcquireError::Withheld(
                crate::domain::intake_identity::MISSING_STAMP
            ))
        ));
        assert!(matches!(
            output::acquire(Some(&scope), &sibling.to_string(), "answer", Some(&stamp)).await,
            Err(output::AcquireError::Withheld("output owner scope changed"))
        ));

        let mut other = scope.clone();
        other.provider = if provider == "claude" {
            "codex"
        } else {
            "claude"
        }
        .into();
        assert!(matches!(
            output::acquire(Some(&other), &child.to_string(), "answer", Some(&stamp)).await,
            Err(output::AcquireError::Withheld("output owner scope changed"))
        ));
        if !reassign {
            if provider == "claude" {
                let report = json!({"status":"pending","reason":"검토 중","check_after_s":1});
                world.report(&turn, report).await;
                let run = world.site.get(&turn.run()).await;
                let age =
                    "UPDATE stage_runs SET check_after=NOW()-INTERVAL '6 minutes' WHERE id=$1";
                world.sql(age, &run["run"]).await;
                tick_engine(&world, Some(world.bots()))
                    .tick(&config)
                    .await
                    .unwrap();
                wake_worker(&world).await;
                let next = world.try_turn().unwrap();
                assert_eq!(next.origin, format!("{}:1", turn.origin));
                assert_eq!(next.channel, child);
                world.leave(&turn).await;
                turn = next;
            }
            if provider == "codex" {
                world
                    .project("next", json!({"agent":"lab-agent","provider":provider}))
                    .await;
                let stop = json!({"mode":"finish","reason":"점검"});
                world.site.done("POST", "/projects/next/stop", stop).await;
                world
                    .site
                    .done("POST", "/projects/next/resume", json!({"reason":"재개"}))
                    .await;
                let path = "/projects/remote/items/design";
                let revision = world.site.get(path).await["item"]["revision"].take();
                let to = json!({"to_project":"next","expected_revision":revision,"reason":"이동"});
                world.site.done("POST", &format!("{path}/move"), to).await;
            }
            world.write(&turn).await;
            let original = turn.origin.clone();
            turn.origin.push_str(":1");
            world.leave(&turn).await;
            turn.origin = original;
        }
        drop(first);
        let _restart = boot();
        assert_eq!(check(child).await, Some(ChannelId::new(parent)));
        let kind = ProviderKind::from_str(provider).unwrap();
        owner_execution::prepare(&kind, Some(&world.site.pool)).await;
        assert_eq!(execution_of(child, provider), scope.execution);
        wake_worker(&world).await;
        assert!(world.quiet());
        if reassign {
            runner_thread::reassign_thread(&world, &config).await;
        } else {
            deliver_final_reply(child, &scope, None).await;
            world.leave(&turn).await;
        }
        assert!(matches!(
            output::acquire(Some(&scope), &child.to_string(), "late", Some(&stamp)).await,
            Err(output::AcquireError::Withheld("output owner revoked"))
        ));
        assert!(matches!(
            origin.start_prompt(&scope.pool).await,
            Err(output::AcquireError::Withheld(_))
        ));
        owner_execution::prepare(&kind, Some(&world.site.pool)).await;
        assert!(execution_of(child, provider).is_none());
        drop(
            output::acquire(Some(&ordinary), &child.to_string(), "이어진 답변", None)
                .await
                .unwrap(),
        );
        assert_eq!(home(), original);
        world.site.close().await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn assigned_project_thread_waits_before_consuming_and_respects_existing_ownership_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::*;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    for occupied in [false, true] {
        let (mut world, config) = remote_stage("claude", 4242).await;
        let _boot = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
        let _hosts =
            crate::config::session_hosts::force_for_test(occupied.then_some(world.node), &[]);
        let id = OwnerIdentity::new("claude", "5000");
        if occupied {
            let mut tx = world.site.pool.begin().await.unwrap();
            custody::lock(&mut tx, &id).await.unwrap();
            let owner = acquire_owner_in_tx(&mut tx, &id, "elsewhere")
                .await
                .unwrap();
            assert!(matches!(owner, AcquireOutcome::AcquiredLocal { .. }));
            tx.commit().await.unwrap();
        }
        wake_worker(&world).await;
        assert!(world.quiet());
        let item = world.site.get("/projects/remote/items/design").await;
        let run = &world.runs(&item["item"]).await[0];
        if occupied {
            assert_eq!(
                run["evidence"]["error"],
                "다른 실행이 이 스레드를 사용하고 있습니다."
            );
            let mut tx = world.site.pool.begin().await.unwrap();
            let owner = read_latest_owner_in_tx(&mut tx, &id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                (owner.owner_instance_id.as_str(), owner.status.as_str()),
                ("elsewhere", "active")
            );
            tx.rollback().await.unwrap();
        } else {
            assert_eq!(run["state"], "reserved");
            assert_eq!(
                run["evidence"]["error"],
                "배정할 컴퓨터에서 이 스레드를 실행할 수 없다"
            );
            assert!(run["evidence"]["thread_id"].is_null());
        }
        world.site.close().await;
    }
    let (mut world, mut config) = remote_stage("claude", 4242).await;
    config.tui_o.as_mut().unwrap().writer.all_tui = Some(false);
    config.tui_o.as_mut().unwrap().turn.all_owned = Some(false);
    install(config.clone());
    let _boot = cutover::test_override::force_boot(BootChannels::validate(&config).unwrap());
    assert!(cutover::intake_route::configured_home("claude", 4242).is_none());
    wake_worker(&world).await;
    assert_eq!(world.try_turn().unwrap().channel, 5000);
    world.site.close().await;
}

#[tokio::test]
async fn project_thread_runs_on_its_registered_node_with_the_selected_model_pg() {
    use crate::services::cluster::node_registry::register_boot_for_tests;
    use crate::services::codex::{CodexLaunchOptions, tui_option_args};
    let agy = json!({"agent":"lab-agent","provider":"antigravity","model":"gemini-pro"});
    for (node, writer) in [
        ("wsl", codex()),
        ("mac", codex()),
        ("wsl", claude()),
        ("mac", claude()),
        ("wsl", agy),
    ] {
        let mut world = World::with(|s| s["workspaces"]["lab"]["nodes"] = json!([node])).await;
        let repo = world.repository();
        world
            .channels(json!({"codex":"4343", "antigravity":"4444"}))
            .await;
        world.shaped("code", writer.clone(), world::commits).await;
        world.add("code", "fix", "초안").await;
        let leader = tick_engine(&world, Some(world.bots()));
        let mut config = (*world.site.config).clone();
        config.cluster.enabled = true;
        config.cluster.instance_id = Some(node.into());
        install(config.clone());
        leader.tick(&config).await.unwrap();
        leader.tick(&config).await.unwrap();
        assert!(world.quiet(), "an unregistered node must wait");
        register_boot_for_tests(
            &world.site.pool,
            &config,
            crate::config::ClusterRole::Runner,
        )
        .await
        .unwrap();
        leader.tick(&config).await.unwrap();
        assert!(
            world.quiet(),
            "the planner cannot start the worker's thread"
        );
        world.node = node;
        let missing = (node == "wsl" && writer["provider"] == "codex").then(|| {
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_REPO_DIR",
                &world.tools.path().join("absent"),
            )
        });
        let worker = world.serve_node(SOON, false);
        if let Some(missing) = missing {
            let item = world.site.get("/projects/code/items/fix").await;
            let id = world.runs(&item["item"]).await[0]["id"]
                .as_str()
                .unwrap()
                .to_owned();
            let path = format!("/project-runs/{id}");
            let waiting = world
                .until(&path, "run", |r| {
                    r["evidence"]["error"]
                        .as_str()
                        .is_some_and(|s| s.contains("github.repo_dirs"))
                })
                .await;
            assert_eq!(waiting["state"], "reserved");
            assert!(waiting["deadline_at"].is_null() && world.quiet());
            drop(missing);
            world
                .until(&path, "run", |r| r["evidence"]["error"].is_null())
                .await;
            leader.tick(&config).await.unwrap();
        }
        let turn = world.turn().await;
        let run = world
            .until(&turn.run(), "run", |run| run["state"] == "started")
            .await;
        assert_eq!(run["node_id"], node);
        let stage = turn.session.as_ref().unwrap();
        let (model, effort) = stage.launch_settings((Some("other".into()), Some("low".into())));
        let has = |args: &[String], key: &str, value: &str| {
            args.windows(2).any(|pair| pair == [key, value])
        };
        match turn.provider.as_str() {
            "codex" => {
                let args = tui_option_args(
                    &CodexLaunchOptions::new("")
                        .with_model(model.as_deref())
                        .with_reasoning_effort(effort.as_deref()),
                    false,
                );
                assert!(has(&args, "-m", "gpt-6.3-astra"));
                assert!(has(&args, "-c", r#"model_reasoning_effort="high""#));
            }
            "claude" => {
                use crate::services::claude_tui::session::{
                    ClaudeTuiLaunchConfig, launch_args_for_test,
                };
                use adk_runtime::services::claude_command::ClaudeBinary;
                let launch = ClaudeTuiLaunchConfig {
                    tmux_session_name: turn.channel.to_string(),
                    working_dir: stage.cwd.as_deref().unwrap().into(),
                    claude_bin: ClaudeBinary::from_fixture_path("claude"),
                    agentdesk_exe: "agentdesk".into(),
                    hook_endpoint: String::new(),
                    session_id: turn.origin.clone(),
                    system_prompt: None,
                    model,
                    resume: false,
                };
                let args = launch_args_for_test(&launch, effort.as_deref()).unwrap();
                assert!(has(&args, "--model", "claude-opus-5-6"));
                assert!(has(&args, "--effort", "max"));
            }
            "antigravity" => {
                let mut launch = crate::services::agy_acp::Launch {
                    program: "agy".into(),
                    cwd: stage.cwd.as_deref().unwrap().into(),
                    resolution: None,
                    args: vec![],
                    env: vec![],
                    unset_env: vec![],
                };
                launch.on_screen(None, &(model, effort));
                assert!(has(&launch.args, "--model", "gemini-pro"));
                assert!(has(&launch.args, "--effort", "low"));
            }
            provider => panic!("unexpected provider {provider}"),
        }
        drop(worker);
        config.cluster.enabled = false;
        leader.tick(&config).await.unwrap();
        world.waits("code", "fix", "no_node").await;
        assert_eq!(world.site.get(&turn.run()).await["run"]["state"], "started");
        config.cluster.enabled = true;
        leader.tick(&config).await.unwrap();
        config.workspaces.get_mut("lab").unwrap().nodes = vec!["elsewhere".to_string()];
        install(config.clone());
        let restarted = world.serve_node(SOON, false);
        world.leave(&turn).await;
        leader.tick(&config).await.unwrap();
        let follow_up = world.turn().await;
        assert_eq!(follow_up.channel, turn.channel);
        assert_eq!(follow_up.origin, format!("{}:1", turn.origin));
        assert!(world.quiet());
        drop(repo);
        world.close(restarted).await;
    }
}

#[tokio::test]
async fn project_thread_launch_prefers_the_most_remaining_signed_in_profile_pg() {
    use crate::domain::provider::ProviderKind;
    use crate::services::chat::org_schema::overlay_from_tmux_session;
    use crate::services::chat::runtime_store::org_schema_path;
    use crate::services::platform::with_provider_execution_context;
    let world = World::open().await;
    let home = world.tools.path().canonicalize().unwrap();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
    let org = org_schema_path().unwrap();
    std::fs::create_dir_all(org.parent().unwrap()).unwrap();
    let ids = [0, 1, 2].map(|_| format!("p{}", uuid::Uuid::new_v4().simple()));
    let mut schema = json!({
        "version":1,"agents":{"lab-agent":{"display_name":"Lab","provider":"codex"}},
        "channels":{"by_id":{"4343":{"agent":"lab-agent","auth_profile":ids[0]}}},
        "provider_auth_fallbacks":{"codex":{"enabled":true,"priority":ids[1..]}}
    });
    for (index, id) in ids.iter().enumerate() {
        let dir = home.join(".adk/profiles/codex").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        if index != 1 {
            File::create(dir.join("auth.json")).unwrap();
        }
        schema["provider_auth_profiles"][id] = json!({"provider":"codex","home":dir});
    }
    std::fs::write(org, serde_yaml::to_string(&schema).unwrap()).unwrap();
    let launch = |channel: u64, saved: Option<String>| {
        let project = Some((4343, saved));
        let preview = crate::services::chat::org_schema::preview_resume_launch_overlay(
            &ProviderKind::Codex,
            channel,
            Some("lab-agent"),
            project.clone(),
        )
        .unwrap();
        let ctx = crate::services::provider_cli::ProviderExecutionContext {
            provider: "codex".into(),
            agent_id: Some("lab-agent".into()),
            channel_id: Some(channel.to_string()),
            project_account: project,
            ..Default::default()
        };
        with_provider_execution_context(ctx, || {
            let actual = overlay_from_tmux_session(ProviderKind::Codex, "project").unwrap();
            assert!(actual.profile_id == preview.profile_id);
            actual.profile_id
        })
    };
    let pool = &world.site.pool;
    let sample = async |index: usize, used: u64| {
        let data =
            json!({"buckets":[{"name":"5h","utilization":used},{"name":"7d","utilization":10}]});
        sqlx::query(
            "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
            VALUES ('codex',$1,$2,EXTRACT(EPOCH FROM NOW())::BIGINT)
            ON CONFLICT (provider, profile_id) DO UPDATE SET data=EXCLUDED.data",
        )
        .bind(&ids[index])
        .bind(data.to_string())
        .execute(pool)
        .await
        .unwrap();
        refresh_provider_pressure_from_db(pool).await;
    };
    assert!(launch(5002, None) == ids[0]);
    sample(0, 80).await;
    sample(1, 5).await;
    sample(2, 40).await;
    assert!(launch(5000, None) == ids[2]);
    sample(0, 20).await;
    assert!(launch(5000, None) == ids[2]);
    assert!(launch(5001, None) == ids[0]);
    assert!(launch(5003, Some(ids[2].clone())) == ids[2]);
    assert!(launch(5004, Some(ids[1].clone())) == ids[0]);
    sample(2, 100).await;
    assert!(launch(5003, Some(ids[2].clone())) == ids[0]);
    assert!(launch(5000, None) == ids[0]);
    world.site.close().await;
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
    assert!(
        turn.session
            .as_ref()
            .is_some_and(|stage| stage.cwd.is_some())
    );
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
        body["pipeline"]["roles"]["reviewer"] = json!([codex(), claude()]);
        body["pipeline"]["stages"][1] = json!({
            "id": "check", "name": "심사", "judges": "make", "criteria": "acceptance",
            "run": {"agent": "reviewer", "brief": "완료 기준을 확인한다"}});
    };
    world.shaped("code", codex(), judged).await;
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
    let tree = writer.cwd.as_ref().unwrap();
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
    assert!(matches!(answer, Ok(Some(session)) if session.cwd.as_ref() == Some(tree)));
    let server = world.serve(SOON);
    world.report(&first, pending(Value::Null)).await;
    world.leave(&first).await;
    let again = world.turn().await;
    assert_eq!(again.channel, first.channel);
    assert_eq!(again.origin, format!("{}:1", first.origin));
    assert_eq!(again.session.as_ref().unwrap().cwd.as_ref().unwrap(), tree);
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
        let reviewed = judge.cwd.as_ref().unwrap();
        assert_ne!(reviewed, tree);
        assert_eq!(git(reviewed, "branch --show-current"), "");
        assert_eq!(git(reviewed, "rev-parse HEAD"), head);
        let kept = fetch_resumable_cwds(&world.site.pool).await.unwrap();
        let root = crate::config::runtime_root().unwrap().join("worktrees");
        let swept = sweep_with_owners(&root, Default::default(), &kept, Some(Default::default()))
            .await
            .unwrap();
        assert_eq!(swept.preserved["database_owner"], 2);
        assert!(std::path::Path::new(tree).is_dir() && std::path::Path::new(reviewed).is_dir());
        if let Some(previous) = previous {
            assert_eq!(review.channel, previous);
        }
        let result =
            json!({"status":"ok","criteria":[{"id":"done","pass":pass,"reason":"검사 결과"}]});
        if !pass {
            let extra = std::path::Path::new(reviewed).join("extra");
            std::fs::write(&extra, "edit").unwrap();
            assert_eq!(world.submit(&review, &result).await.0, 409);
            git(reviewed, "add extra");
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
            let retried = next.session.as_ref().unwrap().cwd.as_ref().unwrap();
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
            assert_eq!(turn.session.as_ref().unwrap().cwd.as_ref().unwrap(), tree);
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
async fn a_chosen_work_folder_is_waited_for_and_used_to_the_end_pg() {
    for nodes in [json!([]), json!(["here"])] {
        chosen_work_folder(nodes).await;
    }
}

async fn chosen_work_folder(nodes: Value) {
    use crate::services::maintenance::jobs::worktree_orphan_sweep::run as sweep;
    use world::git;

    let disk = tempfile::tempdir().unwrap();
    let place = disk.path().canonicalize().unwrap().join("trees");
    let chosen = json!({"here": place});
    let mut world = World::with(|s| {
        s["workspaces"]["lab"]["worktree_dirs"] = chosen;
        s["workspaces"]["lab"]["nodes"] = nodes;
    })
    .await;
    let repo = world.repository();
    world.channels(json!({"codex":"4343"})).await;
    let judged = |body: &mut Value| {
        world::commits(body);
        body["pipeline"]["roles"]["reviewer"] = json!([claude()]);
        body["pipeline"]["stages"][1] = json!({
            "id": "check", "name": "심사", "judges": "make", "criteria": "acceptance",
            "run": {"agent": "reviewer", "brief": "완료 기준을 확인한다"}});
    };
    world.shaped("code", codex(), judged).await;
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let item = world.waits("code", "fix", "work_disk").await;
    assert_eq!(item["pending"]["text"], "외장 디스크를 기다려요");
    let status = world.site.get("/projects/code/status").await;
    assert_eq!(
        status["items"][0]["blocked_reason"],
        "외장 디스크를 기다려요"
    );
    let inside = world.tools.path().join("worktrees");
    assert!(world.quiet() && !place.exists() && !inside.exists());
    assert_eq!(world.runs(&item).await[0]["state"], "reserved");

    std::fs::create_dir(&place).unwrap();
    let turn = world.turn().await;
    let tree = turn.session.as_ref().unwrap().cwd.clone().unwrap();
    let name = format!("project-{}", item["uid"].as_str().unwrap());
    assert_eq!(std::path::Path::new(&tree), place.join("repo").join(&name));
    git(world.tools.path().join("repo"), "worktree prune");
    assert!(crate::services::git::is_managed_worktree_path(&tree));

    let mut moved = (*world.site.config).clone();
    let dirs = &mut moved.workspaces.get_mut("lab").unwrap().worktree_dirs;
    dirs.insert("here".into(), disk.path().display().to_string());
    install(moved);
    git(&tree, "commit --allow-empty -m work");
    let mut report = world::built();
    report["outputs"]["commit"] = json!(git(&tree, "rev-parse HEAD"));
    world.report(&turn, report).await;
    let review = world.turn().await;
    let reviewed = review.session.as_ref().unwrap().cwd.clone().unwrap();
    assert_eq!(
        std::path::Path::new(&reviewed),
        place.join("repo").join(format!("{name}-review-check"))
    );
    git(&tree, "update-ref refs/remotes/origin/work HEAD");
    sweep(world.site.pool.clone()).await.unwrap();
    let passed = json!({"status":"ok","criteria":[{"id":"done","pass":true,"reason":"됩니다"}]});
    world.report(&review, passed).await;
    world.status("code", "fix", "done").await;
    sqlx::query(
        "INSERT INTO sessions (session_key, agent_id, provider, thread_channel_id, status)
         VALUES ('open', 'lab-agent', 'codex', $1, 'idle')",
    )
    .bind(turn.channel.to_string())
    .execute(&world.site.pool)
    .await
    .unwrap();
    sweep(world.site.pool.clone()).await.unwrap();
    assert!(std::path::Path::new(&tree).is_dir() && std::path::Path::new(&reviewed).is_dir());
    sqlx::query("UPDATE sessions SET status='disconnected' WHERE session_key='open'")
        .execute(&world.site.pool)
        .await
        .unwrap();
    sweep(world.site.pool.clone()).await.unwrap();
    assert!(!std::path::Path::new(&tree).exists() && !std::path::Path::new(&reviewed).exists());
    assert!(place.is_dir());
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn a_finished_tree_goes_once_a_branch_keeps_its_work_and_comes_back_pg() {
    use crate::services::maintenance::jobs::worktree_orphan_sweep::run as sweep;
    use world::git;

    let mut world = World::open().await;
    let repo = world.repository();
    world.shaped("code", thread(), world::commits).await;
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    world
        .until(&turn.run(), "run", |run| run["state"] == "started")
        .await;
    let tree = turn.session.as_ref().unwrap().cwd.clone().unwrap();
    let path = std::path::Path::new(&tree);
    let root = world.tools.path().canonicalize().unwrap();
    assert!(path.starts_with(root.join("worktrees/repo")));
    std::fs::write(path.join("draft"), "쓰던 글").unwrap();
    let actions = "/projects/code/items/fix/actions";
    let cancel = json!({"action": "cancel", "reason": "취소"});
    world.site.done("POST", actions, cancel).await;
    world.leave(&turn).await;
    world
        .until(&turn.run(), "run", |run| run["state"] == "settled")
        .await;
    for _ in 0..2 {
        sweep(world.site.pool.clone()).await.unwrap();
        assert!(path.join("draft").is_file());
    }
    let kept = "SELECT (SELECT count(*) FROM project_events WHERE kind = 'worktree_kept'),
                       (SELECT count(*) FROM message_outbox)";
    let kept: (i64, i64) = sqlx::query_as(kept)
        .fetch_one(&world.site.pool)
        .await
        .unwrap();
    assert_eq!(kept, (1, 0));

    git(&tree, "add draft");
    git(&tree, "commit -m draft");
    let head = git(&tree, "rev-parse HEAD");
    let branch = git(&tree, "symbolic-ref --short HEAD");
    git(&tree, "checkout --detach");
    git(&tree, &format!("branch -D {branch}"));
    sweep(world.site.pool.clone()).await.unwrap();
    assert!(path.is_dir(), "no branch keeps this commit");
    git(&tree, &format!("checkout -b {branch}"));
    sweep(world.site.pool.clone()).await.unwrap();
    assert!(!path.exists());

    let reopen = json!({"action": "reopen", "reason": "다시"});
    world.site.done("POST", actions, reopen).await;
    let again = world.turn().await;
    let cwd = again.session.as_ref().unwrap().cwd.as_ref().unwrap();
    assert_eq!(cwd, &tree);
    assert_eq!(git(cwd, "rev-parse HEAD"), head);
    assert!(path.join("draft").is_file());
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn a_branch_conflicting_with_main_resumes_in_its_writer_session_pg() {
    use crate::services::git::GitCommand;
    use world::git;

    let mut world = World::open().await;
    let guard = world.repository();
    let repo = world.tools.path().join("repo");
    world.shaped("code", thread(), world::commits).await;
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let stop = async |world: &World, turn: &world::Turn| {
        let started = |run: &Value| run["state"] == "started";
        world.until(&turn.run(), "run", started).await;
        let why = json!({"mode":"immediate","reason":"점검"});
        world.site.done("POST", "/projects/code/stop", why).await;
        world.leave(turn).await;
        let stopped = |project: &Value| project["control"] == "stopped";
        world.until("/projects/code", "project", stopped).await;
    };
    let resume = async |world: &World| {
        let why = json!({"reason":"재개"});
        world.site.done("POST", "/projects/code/resume", why).await;
    };
    let commit = |root: &std::path::Path, name: &str, text: &str| {
        std::fs::write(root.join(name), text).unwrap();
        git(root, &format!("add {name}"));
        git(root, "commit -m change");
        git(root, "rev-parse HEAD")
    };

    let first = world.turn().await;
    let cwd = first.session.as_ref().unwrap().cwd.clone().unwrap();
    let tree = std::path::Path::new(&cwd);
    commit(tree, "공유.txt", "work");
    std::fs::write(tree.join("draft.txt"), "unsaved").unwrap();
    let main = commit(&repo, "공유.txt", "main");
    stop(&world, &first).await;
    resume(&world).await;

    let told = world.turn().await;
    assert_eq!(told.session.as_ref().unwrap().cwd.as_ref(), Some(&cwd));
    assert!(told.prompt.contains("공유.txt"), "{}", told.prompt);
    assert!(told.prompt.contains(&main), "{}", told.prompt);
    let read = |name: &str| std::fs::read_to_string(tree.join(name)).unwrap();
    assert_eq!(
        (&*read("공유.txt"), &*read("draft.txt")),
        ("work", "unsaved")
    );
    assert_eq!(git(tree, "status --porcelain"), "");

    let head = git(tree, "rev-parse HEAD");
    let merge = GitCommand::new().repo(tree).args(["merge", &main]);
    assert!(merge.run_output().is_err());
    stop(&world, &told).await;
    resume(&world).await;
    let halfway = world.turn().await;
    assert!(halfway.prompt.contains("공유.txt"), "{}", halfway.prompt);
    assert_eq!(git(tree, "rev-parse HEAD"), head);
    commit(tree, "공유.txt", "work and main");

    let latest = commit(&repo, "other.txt", "main");
    let lock = git(
        tree,
        "rev-parse --path-format=absolute --git-path index.lock",
    );
    stop(&world, &halfway).await;
    std::fs::write(&lock, "").unwrap();
    resume(&world).await;
    let explained = |runs: &Value| {
        let mut runs = runs.as_array().unwrap().iter();
        runs.any(|run| {
            let error = run["evidence"]["error"].as_str().unwrap_or_default();
            error.contains("index.lock") && !error.contains('\n')
        })
    };
    world.until("/project-runs", "runs", explained).await;
    assert!(world.quiet());
    std::fs::remove_file(&lock).unwrap();
    let last = world.turn().await;
    assert!(!last.prompt.contains("공유.txt"), "{}", last.prompt);
    assert_eq!(git(tree, &format!("merge-base HEAD {latest}")), latest);
    let mut report = world::built();
    report["outputs"]["commit"] = json!(git(tree, "rev-parse HEAD"));
    world.report(&last, report).await;
    drop(guard);
    world.close(server).await;
}

#[tokio::test]
async fn a_commit_cannot_be_reviewed_by_another_agent_of_its_provider_pg() {
    let mut world = World::open().await;
    let repo = world.repository();
    world.channels(json!({"codex":"4343"})).await;
    let judged = |body: &mut Value| {
        world::commits(body);
        body["pipeline"]["roles"]["reviewer"] = json!([codex()]);
        body["pipeline"]["stages"][1] = json!({
            "id":"check","name":"심사","judges":"make","criteria":"acceptance",
            "run":{"agent":"reviewer","brief":"검사한다"}});
    };
    world.shaped("code", thread(), judged).await;
    let same = json!([{"agent":"loose","provider":"claude"}]);
    let path = "/projects/code/pipeline";
    let mut changed = world.site.get(path).await["pipeline"]["definition"].take();
    changed["roles"]["reviewer"] = same.clone();
    let save = json!({"definition":changed,"expected_revision":1,"reason":"교체"});
    let refused = world.site.send("PUT", path, save).await;
    let refused = refused.refused(422, "pipeline_invalid");
    let problem = &refused["context"]["problems"][0];
    assert_eq!(problem["code"], "judge_without_other_subject");
    sqlx::query(
        "UPDATE project_pipeline_revisions
         SET definition = jsonb_set(definition, '{roles,reviewer}', $1)",
    )
    .bind(&same)
    .execute(&world.site.pool)
    .await
    .unwrap();
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let turn = world.turn().await;
    let mut report = world::built();
    report["outputs"]["commit"] = json!(world::git(
        turn.session.as_ref().unwrap().cwd.as_ref().unwrap(),
        "rev-parse HEAD"
    ));
    world.report(&turn, report).await;
    world.waits("code", "fix", "only_makers_left").await;
    assert!(world.quiet());
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn a_reason_that_comes_late_reaches_the_attempt_already_begun_pg() {
    for (restart, interrupt) in [(false, false), (true, false), (false, true)] {
        joined_recheck(restart, interrupt).await;
    }
}

async fn joined_recheck(restart: bool, interrupt: bool) {
    use crate::services::chat::finish::test_support::native_turn::*;
    use crate::services::chat::queue::input_owner::{
        admission::{Admission, admit_with_context},
        start::original,
    };
    use crate::services::chat::runtime_store::allocate_and_publish_process_generation_for_tests;
    use crate::services::claude_tui::owner_input;
    use crate::services::routines::discord_port::RoutineTurnStartRequest;
    use std::io::Write;

    const WHY: [&str; 2] = ["제목이 빠졌습니다", "버튼이 눌리지 않습니다"];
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
    let _generation = allocate_and_publish_process_generation_for_tests(true);
    let server = world.serve(SOON);
    let failure = json!({"class": "default", "reasons": [WHY[1]]});
    let failed = json!({"status": "ok", "measures": {"score": 0}, "failures": [failure]});
    world.flag("slow-fix.hold");
    world.answers("slow-fix", &failed);
    world.shaped("code", thread(), judged_twice).await;
    world.add("code", "fix", "제목").await;
    let first = world.turn().await;
    world.write(&first).await;
    let begun = world.turn().await;
    let channel = begun.channel;
    let root = world.tools.path().canonicalize().unwrap();
    let authority = adk_runtime::services::dcserver_singleton::acquire_for_tests(&root).unwrap();
    let shared = r3_boot(&root, &authority, &world.site.pool, 1);
    let (f, _, owner) = registered_primary(&shared, &root, channel, &begun.origin).await;
    let (key, _actor) = b2b_active(&f, &shared).await;
    let mut source = f.ticket.source.clone().unwrap();
    let mut file = File::create(&source.transcript).unwrap();
    writeln!(file, "{}", user("own", FRAME)).unwrap();
    source.offset = file.metadata().unwrap().len();
    world.called("slow-fix", 1).await;
    world.lift("slow-fix.hold");
    let late = world.turn().await;
    assert_eq!((late.run(), late.channel), (begun.run(), begun.channel));
    assert!(
        late.prompt.starts_with("늦게 도착한 이유"),
        "{}",
        late.prompt
    );
    world.lift("slow-fix.answer");
    let mailbox = shared.mailbox(key.channel_id);
    let rejected = format!("{}:refused", late.origin);
    for (body, metadata) in [
        ("joined paste", late.metadata.clone()),
        ("refused", json!({"human_input":{"origin_id":rejected}})),
    ] {
        let mut context = json!({"origin":"headless", "metadata":metadata,
            "source":RoutineTurnStartRequest::SOURCE});
        let (item, ticket) = original(&mailbox, ("", channel, body), &mut context)
            .await
            .unwrap();
        let admitted = admit_with_context(&mailbox, &item, ticket, context).await;
        assert!(matches!(admitted, Admission::Accepted(_)), "{admitted:?}");
        let input = (item.message_id, body, None);
        let nonce = item.message_id.to_string();
        let (id, attempt) =
            r3_reserve_at(&shared, channel, input, &nonce, &source, false, false).await;
        r3_owners(&shared)
            .bind_source(channel, &id, source.clone(), 1)
            .await
            .unwrap();
        if body == "joined paste" {
            r3_keyed(&shared, channel, &id, &attempt).await;
        } else {
            let mut target = source.target.value();
            target["_attempt"] = json!(attempt);
            let (_, proof) = owner_input::capture_scope(
                "claude".into(),
                target,
                channel,
                Arc::new(|_| Ok(())),
                Arc::new(|_, _| Ok(())),
                Arc::new(|_| Ok(())),
                || owner_input::vetoed("turn changed"),
            );
            let proof = proof.unwrap();
            owner
                .lock()
                .await
                .confirm_no_first_key(&id, &proof, false)
                .await
                .unwrap();
            mailbox
                .v2_request(move |slot| slot.as_mut().unwrap().refuse_not_sent(&attempt, proof))
                .await
                .unwrap();
            owner.lock().await.ack_no_first_key(&id).await.unwrap();
        }
    }
    let delivered = |r: &Value| r["evidence"]["turn_id"] == late.origin;
    world.until(&late.run(), "run", delivered).await;
    if !interrupt {
        world.report(&late, pending(Value::Null)).await;
    }
    let at = world.site.get(&late.run()).await["run"]["check_after"].clone();
    absorption_before_close(&mut file, "joined paste");
    let mut capture = SupplyCapture::new(&f, &root.join("writer"), true);
    native_poll(&mut capture, &shared).await;
    assert!(receipts(&world.site.pool, key).await.is_empty());
    if interrupt {
        let stop = user("interrupt", "[Request interrupted by user]");
        writeln!(file, "{stop}").unwrap();
    } else {
        writeln!(file, "{CLOSE}").unwrap();
    }
    native_poll(&mut capture, &shared).await;
    let saved = receipts(&world.site.pool, key).await;
    assert_eq!(saved.len(), 1);
    assert!(saved[0].0.contains(&begun.origin));
    assert!(!saved[0].0.contains(&rejected));
    assert!(saved[0].0.contains(&late.origin), "{saved:?}");
    let server = if restart {
        drop(server);
        world.serve(SOON)
    } else {
        server
    };
    let again = world.turn().await;
    if interrupt {
        assert!(at.is_null());
        assert_eq!(saved[0].1.as_deref(), Some("cancelled"));
        assert!(again.prompt.starts_with("결과를 받지 못했습니다"));
    } else {
        assert!(Utc::now() >= serde_json::from_value::<DateTime<Utc>>(at).unwrap());
    }
    assert_eq!(again.origin, format!("{}:2", begun.origin));
    assert_eq!(again.channel, channel);
    assert_eq!(reasons(&world.write(&again).await), WHY);
    let mut steps = world.steps("code", "fix").await;
    steps.retain(|step| step.starts_with("make"));
    assert_eq!(steps, ["make rejected", "make passed"]);
    assert!(world.quiet());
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
        let half = json!({
            "id": id, "title": "반쪽", "repo": "owner/repo", "issue_number": 7,
            "acceptance": [{"id": "done", "text": "된다"}]
        });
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
    let lost = json!({
        "id": "lost", "title": "남는 일", "repo": "owner/repo", "issue_number": 8,
        "acceptance": [{"id": "done", "text": "된다"}]
    });
    world.site.done("POST", "/projects/code/items", lost).await;
    let to = json!({"to_project": "a", "expected_revision": 1, "reason": "옮긴다"});
    let path = "/projects/code/items/lost/move";
    world.site.done("POST", path, to).await;
    assert!(world.sync("OPEN", "", "").await.is_empty());
    world.status("code", "issue-7", "ready").await;
    world.site.close().await;
}

async fn codex_used(world: &World, buckets: Value) {
    provider_used(world, "codex", buckets).await;
}

async fn provider_used(world: &World, provider: &str, buckets: Value) {
    let used = "INSERT INTO rate_limit_cache (provider, profile_id, data, fetched_at)
                VALUES ($2, 'default', $1, EXTRACT(EPOCH FROM NOW())::BIGINT)
                ON CONFLICT (provider, profile_id) DO UPDATE SET data = EXCLUDED.data";
    let used = sqlx::query(used).bind(json!({"buckets": buckets}).to_string());
    used.bind(provider).execute(&world.site.pool).await.unwrap();
    refresh_provider_pressure_from_db(&world.site.pool).await;
}

fn thread_writers(body: &mut Value) {
    world::commits(body);
    body["pipeline"]["roles"]["writer"] = json!([codex(), claude()]);
}

fn fake_project_accounts(world: &World) -> (crate::config::TestEnvVarGuard, String, [String; 2]) {
    use crate::config::TestEnvVarGuard;
    use crate::services::chat::runtime_store::org_schema_path;
    use std::{fs, os::unix::fs::PermissionsExt, path::Path};

    let exe = world.file(
        "cswap",
        r#"#!/bin/sh
case "$1" in
    --list) cat "$0.list";;
    --switch-to) echo '{"switched":true}';;
    *) exit 1;;
esac
"#,
    );
    fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
    let fake = TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CSWAP_PATH",
        Path::new(&exe),
    );
    let ids = [(); 2].map(|_| format!("p{}", uuid::Uuid::new_v4().simple()));
    let mut schema = json!({"version":1,"agents":{},"provider_auth_fallbacks":{"claude":{"project_profiles":ids}}});
    for id in &ids {
        schema["provider_auth_profiles"][id] = json!({"provider":"claude","cswap_account":id});
    }
    let org = org_schema_path().unwrap();
    fs::create_dir_all(org.parent().unwrap()).unwrap();
    fs::write(org, schema.to_string()).unwrap();
    (fake, exe, ids)
}

fn login_sample(exe: &str, ids: &[String; 2], status: &str, second: u64) {
    let reset = Utc::now() + chrono::Duration::hours(1);
    let week = reset + chrono::Duration::days(1);
    let rows = ids
        .iter()
        .enumerate()
        .map(|(i, id)| {
            json!({"number":i+1,"alias":id,"email":format!("{id}@example.test"),
            "usageStatus":if i == 0 {status} else {"ok"}, "usageAgeSeconds":0,
            "usage":{"fiveHour":{"pct":if i == 0 {5} else {second},"resetsAt":reset},
                     "sevenDay":{"pct":10,"resetsAt":week}}})
        })
        .collect::<Vec<_>>();
    let list = json!({"activeAccountNumber":3,"accounts":rows});
    std::fs::write(format!("{exe}.list"), list.to_string()).unwrap();
}

#[tokio::test]
async fn project_session_failure_rechecks_login_and_starts_the_live_account_pg() {
    use crate::services::cswap::CswapService;
    for (cached, second) in [(false, 20), (true, 20), (true, 100)] {
        let mut world = World::open().await;
        let (_fake, exe, ids) = fake_project_accounts(&world);
        let service = CswapService::global();
        service.switch_account("fixture").await.unwrap();
        if cached {
            login_sample(&exe, &ids, "ok", 20);
            service.list_accounts("fixture".into(), None).await.unwrap();
            *world.setup_failure.lock().unwrap() =
                Some("Claude acp session/new failed (-32603): Internal error");
        }
        login_sample(&exe, &ids, "relogin_required", second);
        let _repo = (second == 100).then(|| world.repository());
        if second == 100 {
            world.channels(json!({"codex":"4343"})).await;
            world
                .shaped("code", thread(), |body| {
                    world::commits(body);
                    body["pipeline"]["roles"]["writer"] = json!([claude(), codex()]);
                })
                .await;
        } else {
            world.project("code", thread()).await;
        }
        world.add("code", "fix", "초안").await;
        let engine = tick_engine(&world, Some(world.bots()));
        let config = crate::config::snapshot().unwrap();
        for _ in 0..4 {
            engine.tick(&config).await.unwrap();
        }
        let turn = world.try_turn().unwrap();
        if second == 100 {
            assert_eq!(turn.provider, "codex");
        } else {
            assert_eq!(turn.provider, "claude");
            assert_eq!(
                turn.session.unwrap().project_profile.as_ref(),
                Some(&ids[1])
            );
        }
        let runs = item_runs(&world, "code", "fix").await;
        assert_eq!(runs.len(), 1 + usize::from(cached));
        if cached {
            assert_eq!(runs[0]["executor"]["provider"], "claude");
            assert_eq!(runs[0]["outcome"], "not_started");
            assert!(runs[0]["started_at"].is_null());
        }
        assert_eq!(runs.last().unwrap()["executor"]["provider"], turn.provider);
        for run in &runs {
            let thread = run["evidence"]["thread_id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap();
            assert!(
                world
                    .discord
                    .successful_requests_for(thread)
                    .iter()
                    .all(|p| !p.contains("다시 로그인해야 해요"))
            );
        }
        assert_eq!(runs.last().unwrap()["state"], "started");
        assert!(world.quiet());
        service.switch_account("fixture").await.unwrap();
        world.site.close().await;
    }
}

#[tokio::test]
async fn project_login_wait_tells_each_project_per_outage_once_without_account_details_pg() {
    use crate::services::cswap::CswapService;
    let mut world = World::open().await;
    let (_fake, exe, ids) = fake_project_accounts(&world);
    let service = CswapService::global();
    login_sample(&exe, &ids, "relogin_required", 100);
    service.switch_account("fixture").await.unwrap();
    world.project("code", thread()).await;
    world.add("code", "fix", "초안").await;
    let mut config = (*crate::config::snapshot().unwrap()).clone();
    config.cluster.api_base_url = Some("https://desk.example.com".into());
    world.add("code", "later", "초안").await;
    for _ in 0..5 {
        tick_engine(&world, Some(world.bots()))
            .tick(&config)
            .await
            .unwrap();
    }
    let item = world.site.get("/projects/code/items/fix").await["item"].take();
    assert_eq!(item["pending"]["reason"], "provider_login");
    let text = item["pending"]["text"].as_str().unwrap();
    assert!(text.starts_with("다시 로그인해야 해요"));
    assert!(text.contains("컴퓨터") && !text.contains("한도"));
    assert!(world.runs(&item).await.is_empty());
    let pool = world.site.pool.clone();
    let notices = || {
        sqlx::query_scalar::<_, String>(
            "SELECT content FROM message_outbox
             WHERE target='channel:4242' AND content LIKE '%다시 로그인%'",
        )
        .fetch_all(&pool)
    };
    let posts = notices().await.unwrap();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].contains("초안"));
    assert!(posts[0].to_lowercase().contains("claude") && posts[0].contains("컴퓨터"));
    for id in &ids {
        assert!(!text.contains(id) && posts.iter().all(|p| !p.contains(id)));
    }
    let links: Option<Value> = sqlx::query_scalar(
        "SELECT session_notice->'links' FROM message_outbox WHERE reason_code = 'project_login'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let page = "https://desk.example.com/projects?id=code";
    assert_eq!(links, Some(json!([["프로젝트 보기", page]])));
    let later = world.site.get("/projects/code/items/later").await["item"].take();
    assert_eq!(later["pending"]["reason"], "provider_login");
    assert!(world.runs(&later).await.is_empty());
    assert!(world.quiet());
    login_sample(&exe, &ids, "ok", 20);
    service.switch_account("fixture").await.unwrap();
    tick_engine(&world, Some(world.bots()))
        .tick(&config)
        .await
        .unwrap();
    login_sample(&exe, &ids, "relogin_required", 100);
    service.switch_account("fixture").await.unwrap();
    world.add("code", "again", "초안").await;
    tick_engine(&world, Some(world.bots()))
        .tick(&config)
        .await
        .unwrap();
    assert_eq!(notices().await.unwrap().len(), 2);
    service.switch_account("fixture").await.unwrap();
    world.site.close().await;
}

#[tokio::test]
async fn a_blocked_project_account_hands_the_repair_to_another_model_pg() {
    use crate::db::turns::TerminalOutcome;
    use crate::services::cswap::CswapService;
    use std::fs;

    for before_input in [false, true] {
        let mut world = World::open().await;
        let repo = world.repository();
        let (fake, exe, ids) = fake_project_accounts(&world);
        let base = u64::from(uuid::Uuid::new_v4().as_fields().0);
        let reset = DateTime::from_timestamp(Utc::now().timestamp() + 3600, 0).unwrap();
        let week = reset + chrono::Duration::days(1);
        let sample = async |pct: u64, weekly: u64| {
            let accounts = ids.iter().enumerate().map(|(i, id)| {
                let (hour, day) = if i == 0 { (pct, weekly) } else { (40, 10) };
                json!({
                    "number":base+i as u64, "alias":id, "email":id, "usageStatus":"ok", "usageAgeSeconds":0,
                    "usage":{"fiveHour":{"pct":hour,"resetsAt":reset},
                             "sevenDay":{"pct":day,"resetsAt":week}}
                })
            }).collect::<Vec<_>>();
            let data = json!({"activeAccountNumber":base+2,"accounts":accounts});
            fs::write(format!("{exe}.list"), data.to_string()).unwrap();
            CswapService::global()
                .switch_account("fixture")
                .await
                .unwrap();
        };
        sample(10, 10).await;
        world.channels(json!({"codex":"4343"})).await;
        world
            .shaped("code", thread(), |body| {
                world::commits(body);
                body["pipeline"]["roles"]["writer"] = json!([claude(), codex()]);
            })
            .await;
        world.held.send_replace(before_input);
        let server = world.serve(SOON);
        world.add("code", "fix", "초안").await;
        let (path, until) = if before_input {
            let ready = |runs: &Value| runs[0]["evidence"]["thread_id"].is_string();
            let first = world.until("/project-runs", "runs", ready).await[0].take();
            assert_eq!(first["executor"]["provider"], "claude");
            sample(10, 95).await;
            world.held.send_replace(false);
            (
                format!("/project-runs/{}", first["id"].as_str().unwrap()),
                week - chrono::Duration::hours(3),
            )
        } else {
            let first = world.turn().await;
            assert_eq!(first.provider, "claude");
            assert_eq!(
                first.session.as_ref().unwrap().project_profile.as_ref(),
                Some(&ids[0])
            );
            world
                .until(&first.run(), "run", |r| r["state"] == "started")
                .await;
            sample(10, 95).await;
            world.finish_turn(&first, TerminalOutcome::Failed).await;
            let finish = world.turn().await;
            assert_eq!(finish.channel, first.channel);
            assert_eq!(finish.provider, "claude");
            world
                .until(&first.run(), "run", |r| {
                    r["evidence"]["turn_id"] == finish.origin
                })
                .await;
            sample(100, 95).await;
            world.finish_turn(&finish, TerminalOutcome::Failed).await;
            (first.run(), reset)
        };
        let second = world.turn().await;
        assert_eq!(second.provider, "codex");
        let old = world.until(&path, "run", |r| r["state"] == "settled").await;
        assert_eq!(old["outcome"], "not_started");
        assert_eq!(old["started_at"].is_null(), before_input);
        assert_eq!(
            old["check_after"]
                .as_str()
                .unwrap()
                .parse::<DateTime<Utc>>()
                .unwrap(),
            until
        );
        drop(server);
        CswapService::global()
            .switch_account("fixture")
            .await
            .unwrap();
        drop((repo, fake));
        world.site.close().await;
    }
}

#[tokio::test]
async fn thread_handoff_waits_for_all_channel_accounts_and_then_for_reset_pg() {
    use crate::config::TestEnvVarGuard;
    use crate::db::turns::TerminalOutcome;
    use crate::services::chat::runtime_store::org_schema_path;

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
        first.session.unwrap().cwd.unwrap(),
        second
            .session
            .as_ref()
            .unwrap()
            .cwd
            .as_ref()
            .unwrap()
            .as_str()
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
async fn a_thread_older_than_the_project_accounts_hands_off_at_the_work_line_pg() {
    let mut world = World::open().await;
    let repo = world.repository();
    world.channels(json!({"codex":"4343"})).await;
    world
        .shaped("code", thread(), |body| {
            world::commits(body);
            body["pipeline"]["roles"]["writer"] = json!([claude(), codex()]);
        })
        .await;
    world.held.send_replace(true);
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let ready = |runs: &Value| runs[0]["evidence"]["thread_id"].is_string();
    let first = world.until("/project-runs", "runs", ready).await[0].take();
    assert_eq!(first["executor"]["provider"], "claude");
    assert!(first["evidence"]["project_profile"].is_null());
    let (fake, _, _) = fake_project_accounts(&world);
    let reset = Utc::now().timestamp() + 86_400;
    let weekly = json!([{"name":"7d","utilization":95,"reset":reset}]);
    provider_used(&world, "claude", weekly).await;
    world.held.send_replace(false);
    let path = format!("/project-runs/{}", first["id"].as_str().unwrap());
    let old = world
        .until(&path, "run", |run| run["state"] == "settled")
        .await;
    let until = old["check_after"]
        .as_str()
        .unwrap()
        .parse::<DateTime<Utc>>()
        .unwrap();
    assert_eq!(until.timestamp(), reset - 3 * 3600);
    assert_eq!(world.turn().await.provider, "codex");
    provider_used(&world, "claude", json!([])).await;
    drop((repo, fake));
    world.close(server).await;
}

#[tokio::test]
async fn crossing_the_work_line_during_thread_setup_hands_off_before_input_pg() {
    let mut world = World::open().await;
    let repo = world.repository();
    world.channels(json!({"codex":"4343"})).await;
    world.shaped("code", thread(), thread_writers).await;
    world.held.send_replace(true);
    let server = world.serve(SOON);
    world.add("code", "fix", "초안").await;
    let ready = |runs: &Value| runs[0]["evidence"]["thread_id"].is_string();
    let first = world.until("/project-runs", "runs", ready).await[0].take();
    assert_eq!(first["executor"]["provider"], "codex");
    let tomorrow = Utc::now().timestamp() + 86_400;
    codex_used(
        &world,
        json!([{"name":"7d","utilization":95,"reset":tomorrow}]),
    )
    .await;
    world.held.send_replace(false);
    let turn = world.turn().await;
    codex_used(&world, json!([])).await;
    assert_eq!(turn.provider, "claude");
    let path = format!("/project-runs/{}", first["id"].as_str().unwrap());
    let run = world.site.get(&path).await["run"].take();
    assert_eq!(run["outcome"], "not_started");
    assert!(run["started_at"].is_null());
    assert!(world.quiet());
    drop(repo);
    world.close(server).await;
}

#[tokio::test]
async fn at_the_weekly_work_line_a_model_still_judges_but_makes_nothing_new_pg() {
    let mut world = World::open().await;
    let limits = world.site.get("/rate-limits").await;
    assert_eq!(limits["work_line"], json!({"pct":95, "free_sec":10800}));
    assert_eq!(
        limits["auto_first_company"],
        json!({"하":null, "중":null, "상":null, "극상":"claude"})
    );
    let repo = world.repository();
    world.channels(json!({"codex": "4343"})).await;
    let tomorrow = Utc::now().timestamp() + 86_400;
    codex_used(
        &world,
        json!([{"name": "7d", "utilization": 95, "reset": tomorrow}]),
    )
    .await;
    let server = world.serve(SOON);
    let judged = |body: &mut Value| {
        thread_writers(body);
        body["pipeline"]["roles"]["reviewer"] = json!([codex(), claude()]);
        body["pipeline"]["stages"][1] = json!({
            "id": "check", "name": "심사", "judges": "make", "criteria": "acceptance",
            "run": {"agent": "reviewer", "brief": "완료 기준을 확인한다"}});
    };
    world.shaped("code", thread(), judged).await;
    world.add("code", "fix", "초안").await;
    let made = world.turn().await;
    assert_eq!(made.provider, "claude");
    let mut report = world::built();
    let tree = made.session.as_ref().unwrap().cwd.as_ref().unwrap();
    report["outputs"]["commit"] = json!(world::git(tree, "rev-parse HEAD"));
    world.report(&made, report).await;
    assert_eq!(world.turn().await.provider, "codex");
    drop(repo);
    codex_used(&world, json!([])).await;
    world.close(server).await;
}

#[tokio::test]
async fn a_finish_stop_during_a_tool_poll_wakes_the_runner_again_pg() {
    let world = World::open().await;
    let server = world.serve(SOON);
    let config = crate::config::snapshot().unwrap();
    world.answers("write-late", &pending(json!("late")));
    world.project("code", headless()).await;
    world.add("code", "late", "초안").await;
    let polled = |runs: &Value| runs[0]["state"] == "started" && !runs[0]["check_after"].is_null();
    let run = world.until("/project-runs", "runs", polled).await[0].take();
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
    poll_within(looked, WAIT_CAP, "a tool poll in progress")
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
    assert!(woken.is_ok(), "the stopped tool waits for the fallback");

    world.lift("write-late.answer");
    let server = world.serve(SOON);
    let stopped = |project: &Value| project["control"] == "stopped";
    world.until("/projects/code", "project", stopped).await;
    let run = format!("/project-runs/{}", run["id"].as_str().unwrap());
    assert_eq!(world.site.get(&run).await["run"]["outcome"], "passed");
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
    world.answers("write-first", &pending(json!({"session": "first"})));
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
    let calls = world.calls("write-first").len();
    world.reached("write-first", calls + 2).await;
    world.lift("write-first.answer");
    assert_eq!(world.steps("tools", "first").await, PASSED);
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
    world.called("land-fix", 1).await;
    world.close(back).await;
}

const LATE: &str =
    "UPDATE stage_runs SET reserved_at = NOW() - INTERVAL '11 minutes' WHERE id = $1";
const NO_NODE: &str =
    "실행을 확인할 수 없어요. 작업 컴퓨터의 연결과 허용 목록, 자원과 봇 채널 연결을 확인해 주세요";

#[tokio::test]
async fn a_node_without_the_tool_file_leaves_the_run_unclaimed_pg() {
    let world = World::open().await;
    let config = crate::config::snapshot().unwrap();
    let engine = Engine {
        agent_ports: crate::server::worker_registry::project_agent_ports(),
        close_decision: crate::services::chat::decisions::project::conclude,
        post_goal: crate::services::chat::decisions::project::POST_GOAL,
        pool: world.site.pool.clone(),
        node: world.node.to_owned(),
        bots: Some(world.bots()),
    };
    let worker = world.tools.path().join("worker.py");
    let saved = worker.with_extension("saved");
    std::fs::rename(&worker, &saved).unwrap();
    world.project("code", headless()).await;
    world.add("code", "first", "초안").await;
    engine.tick(&config).await.unwrap();
    let runner = world.runner();
    let item = world.status("code", "first", "running").await;
    for _ in 0..2 {
        let (_, calls) = runner.round(&config).await.unwrap();
        assert!(calls.is_empty());
        let runs = world.runs(&item).await;
        assert_eq!(runs.len(), 1);
        assert!(runs[0]["node_id"].is_null());
        std::fs::write(&worker, b"").unwrap();
    }
    world.sql(LATE, &world.runs(&item).await[0]).await;
    engine.tick(&config).await.unwrap();
    let item = world.waits("code", "first", "no_node").await;
    let missing = "실행할 write 도구 파일(worker.py)이 here에 없어요";
    assert_eq!(item["pending"]["text"], format!("{missing} · {NO_NODE}"));
    let mut elsewhere = (*config).clone();
    elsewhere.workspaces.get_mut("lab").unwrap().nodes = vec!["elsewhere".to_owned()];
    runner.round(&Arc::new(elsewhere)).await.unwrap();
    let item = world.waits("code", "first", "no_node").await;
    assert_eq!(item["pending"]["text"], NO_NODE);
    std::fs::rename(&saved, &worker).unwrap();
    let server = world.serve(SOON);
    assert_eq!(world.steps("code", "first").await, PASSED);
    world.called("write-first", 1).await;
    world.close(server).await;
}

#[tokio::test]
async fn joined_runner_finishes_an_item_with_only_the_published_settings_pg() {
    use crate::config::{ClusterRole, TestEnvVarGuard};
    use crate::domain::provider::ProviderKind;
    use crate::services::cluster::node_registry::register_boot_for_tests;
    use crate::services::settings::join;
    use adk_runtime::services::{org_catalog, provider_auth_profile, runtime_store};

    let world = World::with(|s| s["workspaces"]["lab"]["nodes"] = json!(["here"])).await;
    let home = world.tools.path().canonicalize().unwrap();
    let _home = TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
    let org = runtime_store::org_schema_path().unwrap();
    assert!(org.starts_with(world.tools.path()));
    std::fs::create_dir_all(org.parent().unwrap()).unwrap();
    let mut hub = (*world.site.config).clone();
    hub.cluster.enabled = true;
    hub.cluster.role = ClusterRole::Hub;
    let local = |id| provider_auth_profile::extra_account_home(&ProviderKind::Codex, id).unwrap();
    let schema = json!({
        "version":1, "agents":{},
        "provider_auth_profiles":{
            "main":{"provider":"codex","home":local("main")},
            "spare":{"provider":"codex","home":local("spare")},
            "build":{"provider":"codex","home":local("build"),"env":{"OPENAI_API_KEY":"private-fixture"}},
            "review":{"provider":"claude","cswap_account":"reviewer"}
        },
        "provider_auth_primary_profiles":{"codex":"main"},
        "provider_auth_fallbacks":{
            "codex":{"fallback_profile":"spare","priority":["build","default"]},
            "claude":{"project_profiles":["review"]}
        }
    });
    std::fs::write(org, schema.to_string()).unwrap();
    let pool = &world.site.pool;
    join::publish(pool, &hub).await.unwrap();
    let empty = tempfile::tempdir().unwrap();
    let _runner = TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", empty.path());
    let mut runner = Config::default();
    runner.cluster.enabled = true;
    runner.cluster.role = ClusterRole::Runner;
    runner.cluster.instance_id = Some(world.node.into());
    let joined = join::read(pool, world.node).await.unwrap();
    let supplement = |runner: &mut Config| {
        joined
            .fill(runner, &empty.path().join("agentdesk.yaml"))
            .unwrap();
        let raw = std::fs::read_to_string(empty.path().join("org.yaml")).unwrap();
        assert!(!raw.contains("private-fixture"));
        org_catalog::AuthCatalogSnapshot::from(org_catalog::parse_org_schema(&raw).unwrap())
    };
    let auth = supplement(&mut runner);
    assert_eq!(
        auth.fallback_policies["claude"].project_profiles,
        ["review"]
    );
    let primary = auth.primary_profiles.get("codex").map(String::as_str);
    let launch = provider_auth_profile::resolve(ProviderKind::Codex, primary, None, &auth.profiles)
        .expect("합류 직후에도 Codex 기본 계정으로 세션을 띄울 수 있어야 한다");
    assert!(launch.is_default());
    assert!(primary.is_none());
    assert!(!auth.profiles.contains_key("main"));
    assert!(!auth.profiles.contains_key("build"));
    assert!(!auth.fallback_policies.contains_key("codex"));

    let main = local("main");
    let build = local("build");
    assert!(main.starts_with(empty.path()) && build.starts_with(empty.path()));
    std::fs::create_dir_all(&main).unwrap();
    std::fs::create_dir_all(&build).unwrap();
    std::fs::write(build.join("auth.json"), "{}").unwrap();
    let auth = supplement(&mut runner);
    assert!(!auth.profiles.contains_key("main"));
    assert!(!auth.primary_profiles.contains_key("codex"));
    assert_eq!(auth.profiles["build"].home.as_deref(), build.to_str());
    assert!(auth.profiles["build"].env.is_empty());
    assert!(!auth.fallback_policies.contains_key("codex"));

    std::fs::write(main.join("auth.json"), "{}").unwrap();
    let auth = supplement(&mut runner);
    assert_eq!(auth.primary_profiles["codex"], "main");
    assert!(!auth.fallback_policies.contains_key("codex"));
    let spare = local("spare");
    assert!(spare.starts_with(empty.path()));
    std::fs::create_dir_all(&spare).unwrap();
    std::fs::write(spare.join("auth.json"), "{}").unwrap();
    let auth = supplement(&mut runner);
    assert_eq!(
        auth.fallback_policies["codex"].fallback_profile.as_deref(),
        Some("spare")
    );
    assert_eq!(
        auth.fallback_policies["codex"].priority,
        ["build", "default"]
    );
    let primary = auth.primary_profiles.get("codex").map(String::as_str);
    let launch =
        provider_auth_profile::resolve(ProviderKind::Codex, primary, None, &auth.profiles).unwrap();
    assert_eq!(launch.home.as_ref(), Some(&main));
    register_boot_for_tests(pool, &runner, ClusterRole::Runner)
        .await
        .unwrap();
    install(runner);
    let server = world.serve(SOON);
    world.project("code", headless()).await;
    world.add("code", "joined", "초안").await;
    assert_eq!(world.steps("code", "joined").await, PASSED);
    world.called("write-joined", 1).await;
    world.close(server).await;
}

#[tokio::test]
async fn only_a_listed_node_runs_the_tools_of_a_workspace_pg() {
    let split = |source: &mut Value| {
        source["projects"]["resources"] = json!({"write": 1, "far": 1, "land": 1});
        let mut far = source["workspaces"]["lab"].clone();
        far["nodes"] = json!(["there"]);
        far["tools"]["write"]["resource"] = json!("far");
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
    let item = world.waits("far", "waits", "no_node").await;
    assert_eq!(item["pending"]["text"], "there 꺼져 있음 · 구현 단계");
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
    assert!(world.calls("write-waits").is_empty());

    world.node = "there";
    let there = world.serve(SOON);
    assert_eq!(world.steps("far", "waits").await, PASSED);
    world.called("write-waits", 1).await;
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

fn deployed(body: &mut Value, outputs: Value) {
    body["pipeline"]["roles"]["verifier"] = json!([{"agent": "lab-agent", "provider": "codex"}]);
    body["pipeline"]["stages"] = json!([
        {"id": "make", "name": "Make", "run": {"agent": "writer", "brief": "draft"}, "outputs": {"doc": "data"}},
        {"id": "merge", "name": "Merge", "needs": ["make"], "run": {"tool": "land"}, "outputs": {"main_commit": "commit"}},
        {"id": "deploy", "name": "Deploy", "needs": ["merge"], "run": {"tool": "deploy_receipt"}, "outputs": outputs},
        {"id": "verify", "name": "Verify", "judges": "deploy", "needs": ["merge"], "run": {"agent": "verifier", "brief": "check deployment"}, "criteria": "acceptance"}
    ]);
}

#[tokio::test]
async fn deployment_receipt_starts_the_verifier_without_a_coordinator_pg() {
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
    let verifier = json!({"agent": "lab-agent", "provider": "codex"});
    let found = |pass: bool| json!({"status": "ok", "criteria": [{"id": "done", "pass": pass, "reason": "배포 기록"}]});
    world.channels(json!({"codex": "4343"})).await;
    world.flag("deploy_receipt-release.hold");
    world
        .shaped("release", thread(), |body| {
            deployed(body, json!({"rollout": "data"}));
        })
        .await;
    let sample = json!({
        "item": {"title": "undeployed", "acceptance": [{"id": "done", "text": "deployed"}]},
        "reports": {
            "make": {"status": "ok", "outputs": {"doc": {"text": "draft"}}},
            "merge": {"status": "ok", "outputs": {"main_commit": commit}},
            "deploy": {"status": "ok", "outputs": {"rollout": {"deployed": "b".repeat(40)}}}},
        "expected": "fail"});
    let evals = "/projects/release/evals";
    let asked = json!({"stage": "verify", "candidate": verifier, "samples": vec![sample; 5]});
    world.site.done("POST", evals, asked).await;
    let server = world.serve(SOON);
    for _ in 0..5 {
        let turn = world.turn().await;
        let report = found(false);
        world.report_as("gpt-6.3-astra", &turn, report).await;
    }
    let agreed = |evals: &Value| evals[0]["payload"]["agreement"] == 1.0;
    world.until(evals, "evals", agreed).await;
    world.add("release", "release", "release").await;
    let make = world.turn().await;
    world.write(&make).await;
    world.called("deploy_receipt-release", 1).await;
    assert!(world.quiet());
    world.lift("deploy_receipt-release.hold");
    let verify = world.turn().await;
    let input = &world.work(&verify).await["inputs"];
    assert_eq!(input["merge"]["main_commit"]["hash"], commit);
    assert_eq!(input["deploy"]["rollout"]["value"]["deployed"], commit);
    let mut failed = found(true);
    failed["status"] = json!("failed");
    let (status, refused) = world.submit(&verify, &failed).await;
    assert_eq!(status, 422);
    assert_eq!(refused["context"]["reason"], "failures_without_miss");
    let run = &world.site.get(&verify.run()).await["run"];
    assert!(run["outcome"].is_null());
    assert_eq!(
        world.site.get("/projects/release/items/release").await["item"]["status"],
        "running"
    );
    world.report(&verify, found(true)).await;
    assert_eq!(
        world.steps("release", "release").await,
        [
            "make passed",
            "merge passed",
            "deploy passed",
            "verify passed"
        ]
    );
    assert!(world.quiet());
    world.close(server).await;
}

#[tokio::test]
async fn a_deployed_commit_is_verified_once_without_an_evaluation_or_a_coordinator_pg() {
    let mut world = World::with(|source| {
        source["workspaces"]["lab"]["tools"]["deploy_receipt"] = json!({"argv": ["worker.py"]});
        source["workspaces"]["lab"]["ops_alerts"] = json!(true);
        source["workspaces"]["lab"]["decision_agent"] = json!("lab-agent");
        source["projects"]["judge_eval"] = json!({"min_samples": 5});
    })
    .await;
    world.channels(json!({"codex": "4343"})).await;
    let commit = "a".repeat(40);
    let merged = json!({"status": "ok", "outputs": {"main_commit": commit}});
    let server = world.serve(SOON);
    for (id, kinds) in [
        (
            "release",
            json!({"rollout": "data", "deployed_commit": "commit"}),
        ),
        ("plain", json!({"rollout": "data"})),
    ] {
        let mut receipt = json!({"status": "ok", "outputs": {"rollout": {"deployed": true}}});
        if id == "release" {
            receipt["outputs"]["deployed_commit"] = json!(commit);
        }
        let deploy = format!("deploy_receipt-{id}");
        world.answers(&format!("land-{id}"), &merged);
        world.answers(&deploy, &receipt);
        world.flag(&format!("{deploy}.hold"));
        world
            .shaped(id, thread(), |body| deployed(body, kinds))
            .await;
        sqlx::query("UPDATE projects SET stage_owners = '{\"verify\":\"coord\"}'")
            .execute(&world.site.pool)
            .await
            .unwrap();
        world.add(id, id, id).await;
        let make = world.turn().await;
        world.write(&make).await;
        world.called(&deploy, 1).await;
        assert!(world.quiet());
        world.lift(&format!("{deploy}.hold"));
        if id == "plain" {
            world.waits(id, id, "judge_not_evaluated").await;
            waits::check_waits(&world, Utc::now() + chrono::TimeDelta::minutes(5)).await;
            let alert = world.turn().await;
            assert!(alert.prompt.contains("평가 표본") && alert.prompt.contains("verify"));
            world.leave(&alert).await;
        } else {
            let verify = world.turn().await;
            let input = &world.work(&verify).await["inputs"];
            assert_eq!(input["merge"]["main_commit"]["hash"], commit);
            assert_eq!(input["deploy"]["deployed_commit"]["hash"], commit);
            let mark = json!({"id": "done", "pass": true, "reason": "배포 기록"});
            world
                .report(&verify, json!({"status": "ok", "criteria": [mark]}))
                .await;
            let steps = world.steps(id, id).await;
            let once = steps.iter().filter(|step| step.starts_with("verify"));
            assert_eq!(once.collect::<Vec<_>>(), ["verify passed"]);
        }
        assert!(world.quiet());
    }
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
async fn a_ci_report_is_judged_by_the_stored_history_of_other_items_pg() {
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

    let mut forged = ci_failed(&["suite::never_seen"]);
    forged["measures"]["ci_failure_evidence"] = json!({"complete": true, "repo": "Owner/Repo", "observations": [{
        "test": "suite::never_seen", "repo": "Owner/Repo", "source": "item",
        "item_uid": "00000000-0000-0000-0000-000000000099", "run_id": "forged", "failed_at": Utc::now()
    }]});
    let reports = [("forged", forged), ("known", ci_failed(&["suite::old"]))];
    let mut classes = Vec::new();
    for (item, report) in reports {
        let name = format!("ci_status-{item}");
        world.answers(&name, &report);
        world.add("ci-history", item, item).await;
        let first = world.turn().await;
        world.write(&first).await;
        let repair = world.turn().await;
        world.answers(&name, &passed);
        world.write(&repair).await;
        let done = world.status("ci-history", item, "done").await;
        let runs = world.runs(&done).await;
        let failed = runs
            .iter()
            .find(|run| run["stage_id"] == "ci" && run["outcome"] == "failed");
        classes.push(failed.unwrap()["failures"][0]["class"].clone());
    }
    assert_eq!(classes, ["default", "common"]);
    world.close(server).await;
}

#[tokio::test]
async fn repository_wait_tracks_the_mapping_and_starts_the_same_run_pg() {
    let mut world = waits::ops_world("claude").await;
    drop(world.repository());
    let _fallback = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_REPO_DIR",
        &world.tools.path().join("absent"),
    );
    let mut body = world::draft("code", thread());
    world::commits(&mut body);
    body["project"]["umbrella_issue"] = Value::Null;
    body["project"]["status"] = json!("planned");
    let created = world.site.done("POST", "/projects", body).await;
    let why = &created["local_repo_warning"];
    assert!(
        why.as_str()
            .unwrap()
            .contains("github.repo_dirs.owner/repo")
    );
    let start = json!({"expected_revision":created["project"]["revision"],"status":"active"});
    let active = world.site.done("PATCH", "/projects/code", start).await;
    assert_eq!(&active["local_repo_warning"], why);
    world.add("code", "fix", "수리").await;
    let engine = tick_engine(&world, Some(world.bots()));
    let tick = async || {
        engine
            .tick(&crate::config::snapshot().unwrap())
            .await
            .unwrap()
    };
    tick().await;
    tick().await;
    let path = "/projects/code/items/fix";
    let item = world.site.get(path).await["item"].take();
    assert_eq!(item["pending"]["text"], *why);
    assert_eq!(item["phases"][0]["kind"], "repo_unmapped");
    let counts = world.site.get("/projects/code").await["project"]["counts"].take();
    assert_eq!(counts["active"], 0);
    assert_eq!(counts["pending"], 1);
    let events = async || {
        crate::db::projects::events::list(&world.site.pool, "code", Some("run_changed"), 0)
            .await
            .unwrap()
    };
    let before = events().await;
    tick().await;
    assert_eq!(events().await.len(), before.len());
    let run = world.runs(&item).await[0]["id"].clone();
    let wrong = world.tools.path().join("wrong");
    std::fs::create_dir(&wrong).unwrap();
    world::git(&wrong, "init");
    world::git(
        &wrong,
        "remote add origin https://github.com/owner/other.git",
    );
    let configure = |dir: &str| {
        let yaml = format!("server: {{}}\ngithub:\n  repo_dirs: {{'owner/repo': '{dir}'}}");
        let path = world.file("mapping.yaml", &yaml);
        let mut config = crate::config::load_from_path(std::path::Path::new(&path)).unwrap();
        config.workspaces = world.site.config.workspaces.clone();
        config.projects = world.site.config.projects.clone();
        install(config);
    };
    configure("wrong");
    let previous = crate::config::snapshot().unwrap();
    configure("repo");
    engine.tick(&previous).await.unwrap();
    let mismatch = world.site.get(path).await["item"]["pending"].take();
    let text = mismatch["text"].as_str().unwrap();
    assert!(text.contains("github.repo_dirs.owner/repo") && text.contains("owner/other"));
    waits::check_waits(&world, Utc::now() + chrono::TimeDelta::minutes(6)).await;
    let alert = world.turn().await;
    assert!(alert.prompt.contains("owner/other"), "{}", alert.prompt);
    world.leave(&alert).await;
    tick().await;
    let turn = world.turn().await;
    assert_eq!(world.site.get(&turn.run()).await["run"]["id"], run);
    assert!(
        turn.session
            .as_ref()
            .is_some_and(|stage| stage.cwd.is_some())
    );
    assert!(world.site.get(path).await["item"]["pending"].is_null());
    assert!(world.quiet());
    world.site.close().await;
}

#[tokio::test]
async fn a_workspace_keeps_only_work_folders_its_computer_can_use_pg() {
    let world = World::open().await;
    let root = world.tools.path().canonicalize().unwrap();
    let file = crate::config::config_path::config_path_in(&root);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    crate::config::save_to_path(&file, &world.site.config).unwrap();
    let place = root.join("trees");
    std::fs::create_dir(&place).unwrap();
    std::os::unix::fs::symlink(&place, root.join("alias")).unwrap();
    let path = "/workspaces/lab";
    for (node, dir, why) in [
        ("here", "trees".into(), "절대 경로"),
        (
            "here",
            root.join("absent").display().to_string(),
            "찾지 못했어요",
        ),
        ("here", root.join("alias").display().to_string(), "링크"),
        ("here", "/".into(), "그 안에"),
        ("away", place.display().to_string(), "물어보지 못했어요"),
    ] {
        let body = json!({"worktree_dirs": {node: dir}});
        let refused = world.site.send("PATCH", path, body).await;
        let refused = refused.refused(422, "worktree_dir_unusable");
        assert!(
            refused["error"].as_str().unwrap().contains(why),
            "{refused}"
        );
    }
    let body = json!({"worktree_dirs": {"here": place}});
    let missing = world
        .site
        .send("PATCH", "/workspaces/none", body.clone())
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let saved = world.site.done("PATCH", path, body).await;
    assert_eq!(saved["worktree_dirs"], json!({"here": place}));
    let listed = world.site.get("/workspaces").await;
    assert_eq!(
        listed["workspaces"][0]["worktree_dirs"],
        json!({"here": place})
    );
    let written = crate::config::load_from_path(&file).unwrap();
    assert_eq!(
        written.workspaces["lab"].worktree_dirs["here"],
        place.display().to_string()
    );
    let body = json!({"worktree_dirs": {"here": null}});
    let cleared = world.site.done("PATCH", path, body).await;
    assert_eq!(cleared["worktree_dirs"], json!({}));
    world.site.close().await;
}

async fn computers(nodes: &[&str]) -> (World, Config) {
    computers_for(nodes, "claude").await
}

async fn computers_for(nodes: &[&str], provider: &str) -> (World, Config) {
    let world = World::with(|s| {
        s["workspaces"]["lab"]["nodes"] = json!(nodes);
        s["projects"]["max_agent_runs"] = json!(1);
    })
    .await;
    let mut config = (*world.site.config).clone();
    config.cluster.enabled = true;
    install(config.clone());
    for node in ["left", "right"] {
        ready_input_worker(&world.site.pool, node, provider).await;
    }
    if provider != "claude" {
        world.channels(json!({(provider): "4343"})).await;
    }
    let writer = match provider {
        "claude" => thread(),
        _ => json!({"agent": "lab-agent", "provider": provider}),
    };
    world
        .shaped("code", writer, |body| {
            observes(body);
            body["project"]["max_active_items"] = json!(8);
        })
        .await;
    (world, config)
}

async fn plan_with(world: &World, config: &Config, online: &[&str]) {
    sqlx::query(
        "UPDATE worker_nodes SET last_heartbeat_at = CASE WHEN instance_id = ANY($1)
             THEN NOW() ELSE NOW() - INTERVAL '1 hour' END",
    )
    .bind(online)
    .execute(&world.site.pool)
    .await
    .unwrap();
    let leader = tick_engine(world, Some(world.bots()));
    for _ in 0..3 {
        leader.tick(config).await.unwrap();
    }
}

#[cfg(target_os = "linux")]
async fn wake_at(world: &mut World, node: &'static str) -> Option<world::Turn> {
    let home = std::mem::replace(&mut world.node, node);
    wake_worker(world).await;
    world.node = home;
    let turn = world.try_turn().ok();
    assert!(world.quiet());
    turn
}

async fn placed(world: &World, ids: &[&str]) -> Vec<Option<String>> {
    let mut nodes = Vec::new();
    for id in ids {
        let run = item_runs(world, "code", id).await.pop();
        nodes.push(run.and_then(|run| run["node_id"].as_str().map(str::to_owned)));
    }
    nodes
}

fn at(node: &str) -> Option<String> {
    Some(node.to_owned())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn agent_runs_spread_over_the_listed_computers_within_their_seats_pg() {
    let both = ["left", "right"];
    let (mut world, config) = computers(&both).await;
    let ids = ["one", "two", "three"];
    for id in ids {
        world.add("code", id, "초안").await;
    }
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &ids).await, [at("left"), None, at("right")]);
    let waiting = world.waits("code", "two", "agent_runs_full").await;
    assert_eq!(waiting["pending"]["text"], "시작할 자리가 나기를 기다려요");
    let first = wake_at(&mut world, "left").await.unwrap();
    let second = wake_at(&mut world, "right").await.unwrap();
    assert!(first.prompt.contains("one") && second.prompt.contains("three"));
    plan_with(&world, &config, &both).await;
    for node in both {
        assert!(wake_at(&mut world, node).await.is_none());
    }
    world.write(&second).await;
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["two"]).await, [at("right")]);
    assert!(wake_at(&mut world, "left").await.is_none());
    let third = wake_at(&mut world, "right").await.unwrap();
    assert!(third.prompt.contains("two"));
    world.site.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_agent_run_goes_to_the_computer_with_the_most_free_seats_pg() {
    let both = ["left", "right"];
    let (mut world, mut config) = computers(&both).await;
    config.projects.max_agent_runs = 2;
    install(config.clone());
    let ids = ["one", "two", "three"];
    for id in ids {
        world.add("code", id, "초안").await;
    }
    plan_with(&world, &config, &both).await;
    let nodes = placed(&world, &ids).await;
    let on = |node: &str| nodes.iter().filter(|by| **by == at(node)).count();
    assert_eq!((on("left"), on("right")), (2, 1), "{nodes:?}");
    world.add("code", "four", "초안").await;
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["four"]).await, [at("right")]);
    assert!(world.quiet());
    world.site.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_assigned_run_moves_once_when_its_computer_is_lost_before_the_start_pg() {
    use crate::db::projects::runs::consume_expected;
    let both = ["left", "right"];
    let (mut world, mut config) = computers(&both).await;
    config.workspaces.get_mut("lab").unwrap().worktree_dirs =
        both.map(|node| (node.into(), format!("/{node}"))).into();
    world.add("code", "one", "초안").await;
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["one"]).await, [at("left")]);
    let before = item_runs(&world, "code", "one").await;
    world
        .sql(
            "UPDATE stage_runs SET evidence = evidence || '{\"error\": \"폴더 없음\"}' WHERE id = $1",
            &before[0],
        )
        .await;
    plan_with(&world, &config, &["right"]).await;
    assert_eq!(placed(&world, &["one"]).await, [at("right")]);
    let id = before[0]["id"].as_str().unwrap().parse().unwrap();
    let late = consume_expected(
        &world.site.pool,
        &config.workspaces,
        &config.projects.resources,
        id,
        "left",
        Some(&at("left")),
    )
    .await;
    assert!(late.is_err());
    plan_with(&world, &config, &both).await;
    assert!(wake_at(&mut world, "left").await.is_none());
    let turn = wake_at(&mut world, "right").await.unwrap();
    assert!(turn.prompt.contains("one"));
    for node in both {
        assert!(wake_at(&mut world, node).await.is_none());
    }
    let after = item_runs(&world, "code", "one").await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["id"], before[0]["id"]);
    assert_eq!(after[0]["node_id"], "right");
    assert_eq!(before[0]["evidence"]["worktree_dir"], "/left");
    assert_eq!(after[0]["evidence"]["worktree_dir"], "/right");
    assert_eq!(after[0]["state"], "started");
    assert!(after[0]["evidence"]["error"].is_null());

    world.add("code", "two", "초안").await;
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["two"]).await, [at("left")]);
    plan_with(&world, &config, &["right"]).await;
    assert_eq!(placed(&world, &["two"]).await, [None]);
    let item = world.site.get("/projects/code/items/two").await["item"].take();
    assert_eq!(item["pending"]["reason"], "seat", "{item}");
    plan_with(&world, &config, &[]).await;
    let item = world.site.get("/projects/code/items/two").await["item"].take();
    assert_eq!(item["pending"]["reason"], "no_node", "{item}");
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["two"]).await, [at("left")]);
    world.site.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_started_run_stays_on_its_lost_computer_and_a_later_attempt_may_move_pg() {
    use crate::domain::pipeline::Outcome;
    let both = ["left", "right"];
    let (mut world, config) = computers(&both).await;
    world.add("code", "one", "초안").await;
    plan_with(&world, &config, &both).await;
    let first = wake_at(&mut world, "left").await.unwrap();
    plan_with(&world, &config, &["right"]).await;
    assert!(wake_at(&mut world, "right").await.is_none());
    let runs = item_runs(&world, "code", "one").await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["node_id"], "left");
    let item = world.site.get("/projects/code/items/one").await["item"].take();
    assert_eq!(item["pending"]["reason"], "no_node", "{item}");
    let uid = item["uid"].as_str().unwrap().parse().unwrap();
    let id = runs[0]["id"].as_str().unwrap().parse().unwrap();
    crate::db::projects::runs::change(
        &world.site.pool,
        &config.workspaces,
        uid,
        false,
        "tester",
        |open| {
            Ok(open
                .case
                .end(id, Outcome::Cancelled, "컴퓨터가 꺼졌습니다.")?)
        },
    )
    .await
    .unwrap();
    plan_with(&world, &config, &["right"]).await;
    let next = wake_at(&mut world, "right").await.unwrap();
    assert_ne!(next.channel, first.channel);
    let runs = item_runs(&world, "code", "one").await;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1]["node_id"], "right");
    plan_with(&world, &config, &both).await;
    assert!(wake_at(&mut world, "left").await.is_none());
    sqlx::query("INSERT INTO sessions (session_key, provider, channel_id, status) VALUES ('off', 'claude', $1, 'turn_active')")
        .bind(next.channel.to_string())
        .execute(&world.site.pool)
        .await
        .unwrap();
    let cancel = json!({"action": "cancel", "reason": "취소"});
    let path = "/projects/code/items/one/actions";
    world.site.done("POST", path, cancel).await;
    plan_with(&world, &config, &["left"]).await;
    assert!(item_runs(&world, "code", "one").await[1]["outcome"].is_null());
    sqlx::query("UPDATE sessions SET status = 'idle' WHERE session_key = 'off'")
        .execute(&world.site.pool)
        .await
        .unwrap();
    plan_with(&world, &config, &["left"]).await;
    let runs = item_runs(&world, "code", "one").await;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1]["outcome"], "cancelled");
    world.site.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_computer_without_the_login_is_never_chosen_pg() {
    let both = ["left", "right"];
    let told = async |world: &World| -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'project_login'",
        )
        .fetch_one(&world.site.pool)
        .await
        .unwrap()
    };
    let recheck = async |world: &World| {
        sqlx::query("UPDATE stage_runs SET check_after = NOW() - INTERVAL '1 second' WHERE check_after > NOW()")
                .execute(&world.site.pool)
                .await
                .unwrap();
    };
    for provider in ["claude", "codex"] {
        let (mut world, config) = computers_for(&both, provider).await;
        let login = async |world: &World, node: &str, found: bool| {
            sqlx::query("UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,ARRAY['execution_readiness','providers',$3,'credential_profiles','default'],to_jsonb($2)) WHERE instance_id=$1")
            .bind(node).bind(found).bind(provider).execute(&world.site.pool).await.unwrap();
        };
        login(&world, "left", false).await;
        world.add("code", "one", "초안").await;
        world.add("code", "two", "초안").await;
        plan_with(&world, &config, &both).await;
        let nodes = placed(&world, &["one", "two"]).await;
        assert_eq!(nodes, [at("right"), None]);
        world.waits("code", "two", "agent_runs_full").await;
        assert!(wake_at(&mut world, "left").await.is_none());
        let first = wake_at(&mut world, "right").await.unwrap();
        login(&world, "left", true).await;
        let leader = tick_engine(&world, Some(world.bots()));
        leader.tick(&config).await.unwrap();
        assert_eq!(placed(&world, &["two"]).await, [None]);
        assert_eq!(item_runs(&world, "code", "two").await.len(), 1);
        for node in both {
            login(&world, node, false).await;
        }
        plan_with(&world, &config, &both).await;
        world.waits("code", "two", "provider_login").await;
        assert_eq!(told(&world).await, 1, "{provider}");
        login(&world, "left", true).await;
        plan_with(&world, &config, &both).await;
        assert_eq!(placed(&world, &["two"]).await, [at("left")]);

        sqlx::query("UPDATE worker_nodes SET capabilities = capabilities #- '{execution_readiness,providers}'")
            .execute(&world.site.pool)
            .await
            .unwrap();
        let refuse = async |world: &mut World, node: &'static str| {
            *world.setup_failure.lock().unwrap() = Some("invalid_grant");
            assert!(wake_at(world, node).await.is_none());
            assert!(world.setup_failure.lock().unwrap().is_none());
        };
        world.write(&first).await;
        assert_eq!(told(&world).await, 1, "{provider}");
        refuse(&mut world, "left").await;
        plan_with(&world, &config, &both).await;
        assert_eq!(placed(&world, &["two"]).await, [at("right")], "{provider}");
        assert_eq!(told(&world).await, 1, "{provider}");
        let tries = item_runs(&world, "code", "two").await.len();
        refuse(&mut world, "right").await;
        for _ in 0..2 {
            plan_with(&world, &config, &both).await;
            world.waits("code", "two", "provider_login").await;
            assert_eq!(item_runs(&world, "code", "two").await.len(), tries);
            assert_eq!(told(&world).await, 2, "{provider}");
        }
        recheck(&world).await;
        plan_with(&world, &config, &both).await;
        let node = placed(&world, &["two"]).await[0].clone().unwrap();
        let (node, other) = if node == "left" {
            ("left", "right")
        } else {
            ("right", "left")
        };
        let turn = wake_at(&mut world, node).await.unwrap();
        world.write(&turn).await;
        for id in ["three", "four"] {
            world.add("code", id, "초안").await;
            plan_with(&world, &config, &both).await;
        }
        let nodes = placed(&world, &["three", "four"]).await;
        assert_eq!(nodes, [at(node), None], "{provider}");
        sqlx::query("INSERT INTO sessions (session_key, provider, instance_id) VALUES ('recovered', $1, $2)")
            .bind(provider)
            .bind(other)
            .execute(&world.site.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO turns (turn_id, session_key, channel_id, provider, started_at, finished_at, terminal_outcome,
                terminal_confirmed_at)
             VALUES ('recovered', 'recovered', '1', $1, NOW(), NOW(), 'completed', NOW())",
        )
        .bind(provider)
        .execute(&world.site.pool)
        .await
        .unwrap();
        plan_with(&world, &config, &both).await;
        assert_eq!(placed(&world, &["four"]).await, [at(other)]);
        refuse(&mut world, node).await;
        refuse(&mut world, other).await;
        plan_with(&world, &config, &both).await;
        assert_eq!(told(&world).await, 3, "{provider}");
        world.site.close().await;
    }
    for provider in ["claude", "codex"] {
        let (world, config) = computers_for(&[], provider).await;
        *world.setup_failure.lock().unwrap() = Some("invalid_grant");
        world.add("code", "one", "초안").await;
        for _ in 0..2 {
            plan_with(&world, &config, &both).await;
            assert!(world.setup_failure.lock().unwrap().is_none());
            assert_eq!(item_runs(&world, "code", "one").await.len(), 1);
            world.waits("code", "one", "provider_login").await;
            assert_eq!(told(&world).await, 1, "{provider}");
        }
        recheck(&world).await;
        plan_with(&world, &config, &both).await;
        assert_eq!(item_runs(&world, "code", "one").await.len(), 2);
        world.site.close().await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn login_notice_posts_once_across_restart_until_recovery_pg() {
    let both = ["left", "right"];
    let told = async |world: &World| -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_outbox WHERE reason_code = 'project_login'",
        )
        .fetch_one(&world.site.pool)
        .await
        .unwrap()
    };
    for provider in ["claude", "codex"] {
        let (mut world, config) = computers_for(&both, provider).await;
        let login = async |world: &World, node: &str, found: bool| {
            sqlx::query(
                "UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,ARRAY['execution_readiness','providers',$3,'credential_profiles','default'],to_jsonb($2)) WHERE instance_id=$1",
            )
            .bind(node)
            .bind(found)
            .bind(provider)
            .execute(&world.site.pool)
            .await
            .unwrap();
        };
        for node in both {
            login(&world, node, false).await;
        }
        world.add("code", "one", "초안").await;
        plan_with(&world, &config, &both).await;
        world.waits("code", "one", "provider_login").await;
        assert_eq!(told(&world).await, 1, "{provider}");

        sqlx::query(
            "UPDATE worker_nodes SET capabilities = capabilities #- '{execution_readiness,providers}'",
        )
        .execute(&world.site.pool)
        .await
        .unwrap();
        plan_with(&world, &config, &[]).await;
        plan_with(&world, &config, &both).await;
        for node in both {
            ready_input_worker(&world.site.pool, node, provider).await;
            login(&world, node, false).await;
        }
        plan_with(&world, &config, &both).await;
        assert_eq!(told(&world).await, 1, "{provider}");

        login(&world, "left", true).await;
        plan_with(&world, &config, &both).await;
        assert_eq!(placed(&world, &["one"]).await, [at("left")], "{provider}");
        for node in both {
            login(&world, node, false).await;
        }
        plan_with(&world, &config, &both).await;
        assert_eq!(told(&world).await, 2, "{provider}");

        login(&world, "left", true).await;
        plan_with(&world, &config, &both).await;
        let turn = wake_at(&mut world, "left").await.unwrap();
        world.write(&turn).await;
        sqlx::query(
            "UPDATE worker_nodes SET capabilities = capabilities #- '{execution_readiness,providers}'",
        )
        .execute(&world.site.pool)
        .await
        .unwrap();
        world.add("code", "two", "초안").await;
        plan_with(&world, &config, &both).await;
        let first_node = placed(&world, &["two"]).await[0].clone().unwrap();
        let order = if first_node == "left" {
            ["left", "right"]
        } else {
            ["right", "left"]
        };
        for node in order {
            *world.setup_failure.lock().unwrap() = Some("invalid_grant");
            assert!(wake_at(&mut world, node).await.is_none());
            assert!(world.setup_failure.lock().unwrap().is_none());
            plan_with(&world, &config, &both).await;
        }
        world.waits("code", "two", "provider_login").await;
        assert_eq!(told(&world).await, 3, "{provider}");
        plan_with(&world, &config, &[]).await;
        plan_with(&world, &config, &both).await;
        assert_eq!(told(&world).await, 3, "{provider}");
        world.site.close().await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_workspace_with_one_computer_never_uses_another_pg() {
    let both = ["left", "right"];
    let (mut world, config) = computers(&["left"]).await;
    world.add("code", "one", "초안").await;
    world.add("code", "two", "초안").await;
    plan_with(&world, &config, &both).await;
    let ids = ["one", "two"];
    assert_eq!(placed(&world, &ids).await, [at("left"), None]);
    world.waits("code", "two", "agent_runs_full").await;
    plan_with(&world, &config, &["right"]).await;
    assert_eq!(placed(&world, &ids).await, [at("left"), None]);
    let item = world.site.get("/projects/code/items/one").await["item"].take();
    assert_eq!(item["pending"]["text"], "left 꺼져 있음 · 구현 단계");
    assert!(wake_at(&mut world, "right").await.is_none());
    plan_with(&world, &config, &both).await;
    assert!(wake_at(&mut world, "left").await.is_some());
    world.site.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_review_on_another_computer_receives_the_pushed_commit_pg() {
    use world::git;
    let both = ["left", "right"];
    let (mut world, mut config) = computers(&both).await;
    let _repo = world.repository();
    let base = world.tools.path().canonicalize().unwrap();
    let source = base.join("repo");
    git(&source, "init --bare ../origin.git");
    let rewrite = format!(
        "config url.{}.insteadOf https://github.com/Owner/Repo.git",
        base.join("origin.git").display()
    );
    git(&source, &rewrite);
    git(&source, "push origin main");
    git(&source, "clone --no-hardlinks . ../other");
    let other = base.join("other");
    git(
        &other,
        "remote set-url origin https://github.com/Owner/Repo.git",
    );
    git(&other, &rewrite);
    world.channels(json!({"codex": "4343"})).await;
    world
        .shaped("tree", claude(), |body| {
            world::commits(body);
            body["project"]["umbrella_issue"] = json!(77);
            body["pipeline"]["roles"]["reviewer"] = json!([codex()]);
            body["pipeline"]["stages"][1] = json!({
                "id": "check", "name": "심사", "judges": "make", "criteria": "acceptance",
                "run": {"agent": "reviewer", "brief": "완료 기준을 확인한다"}});
        })
        .await;
    world.add("tree", "fix", "초안").await;
    plan_with(&world, &config, &["left"]).await;
    let turn = wake_at(&mut world, "left").await.unwrap();
    let tree = turn.session.as_ref().unwrap().cwd.clone().unwrap();
    git(&tree, "commit --allow-empty -m work");
    let head = git(&tree, "rev-parse HEAD");
    let branch = world.work(&turn).await["item"]["branch"].take();
    let push = format!(
        "git push origin HEAD:refs/heads/{}",
        branch.as_str().unwrap()
    );
    assert!(turn.prompt.contains(&push), "{}", turn.prompt);
    git(&tree, push.trim_start_matches("git "));
    let mut report = world::built();
    report["outputs"]["commit"] = json!(head);
    world.report(&turn, report).await;
    plan_with(&world, &config, &["right"]).await;
    config.github = serde_json::from_value(json!({"repo_dirs": {"Owner/Repo": other}})).unwrap();
    install(config);
    let review = wake_at(&mut world, "right").await.unwrap();
    assert_eq!(review.provider, "codex");
    let reviewed = review.session.as_ref().unwrap().cwd.clone().unwrap();
    assert_eq!(git(&reviewed, "rev-parse HEAD"), head);
    world.site.close().await;
}

pub(super) async fn load_is(
    world: &World,
    node: &str,
    free_memory: u64,
    used_cpu: f64,
    ttl_ms: i64,
) {
    let now = Utc::now().timestamp_millis();
    let sample = json!({"schema": 1, "observed_at_ms": now, "expires_at_ms": now + ttl_ms,
        "cpu": {"usage_percent": used_cpu},
        "memory": {"total_bytes": 100, "used_bytes": 100 - free_memory, "available_bytes": free_memory}});
    sqlx::query(
        "UPDATE worker_nodes SET capabilities = capabilities || jsonb_build_object('machine_resources', $2::jsonb)
         WHERE instance_id = $1",
    )
    .bind(node)
    .bind(sample)
    .execute(&world.site.pool)
    .await
    .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_computer_without_headroom_gets_no_new_run_until_it_recovers_pg() {
    let both = ["left", "right"];
    let (mut world, mut config) = computers(&both).await;
    config.projects.max_agent_runs = 8;
    install(config.clone());
    let fresh = 600_000;
    for (id, left, right, expected) in [
        ("memory", Some((5, 20.0, fresh)), (60, 20.0, fresh), "right"),
        (
            "busy-cpu",
            Some((60, 100.0, fresh)),
            (60, 100.0, fresh),
            "left",
        ),
        ("stale", Some((5, 97.0, -1)), (60, 20.0, fresh), "left"),
        ("unknown", None, (5, 20.0, fresh), "left"),
    ] {
        sqlx::query("UPDATE worker_nodes SET capabilities = capabilities - 'machine_resources'")
            .execute(&world.site.pool)
            .await
            .unwrap();
        if let Some((free, used, ttl)) = left {
            load_is(&world, "left", free, used, ttl).await;
        }
        load_is(&world, "right", right.0, right.1, right.2).await;
        world.add("code", id, "초안").await;
        plan_with(&world, &config, &both).await;
        assert_eq!(placed(&world, &[id]).await, [at(expected)], "{id}");
    }

    load_is(&world, "left", 5, 20.0, fresh).await;
    load_is(&world, "right", 5, 20.0, fresh).await;
    world.project("tools", headless()).await;
    world.answers("write-build", &world::built());
    world.add("code", "last", "초안").await;
    world.add("tools", "build", "초안").await;
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["last"]).await, [None]);
    let item = world.waits("code", "last", "node_strained").await;
    assert_eq!(item["pending"]["reason"], "node_strained", "{item}");
    assert_eq!(
        item["pending"]["text"],
        "컴퓨터의 메모리에 여유가 나기를 기다려요"
    );
    let config = std::sync::Arc::new(config);
    world.node = "left";
    let (_, calls) = world.runner().round(&config).await.unwrap();
    assert_eq!(calls.len(), 1);
    for call in calls {
        call.await.unwrap();
    }
    load_is(&world, "left", 60, 20.0, fresh).await;
    world.node = "here";
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["last"]).await, [at("left")]);
    let build = item_runs(&world, "tools", "build").await;
    assert_eq!(build[0]["node_id"], "left");
    assert!(build[0]["evidence"]["node_strained"].is_null());
    world.site.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_resting_session_resumes_only_when_its_computer_has_headroom_pg() {
    let both = ["left", "right"];
    let (mut world, config) = computers(&both).await;
    world.add("code", "one", "초안").await;
    plan_with(&world, &config, &both).await;
    let first = wake_at(&mut world, "left").await.unwrap();
    let report = json!({"status": "pending", "reason": "검토 중", "check_after_s": 1});
    world.report(&first, report).await;
    world.leave(&first).await;
    let run = item_runs(&world, "code", "one").await.remove(0);
    world
        .sql(
            "UPDATE stage_runs SET check_after = NOW() - INTERVAL '1 second' WHERE id = $1",
            &run,
        )
        .await;
    load_is(&world, "left", 5, 20.0, 600_000).await;
    plan_with(&world, &config, &both).await;
    assert!(wake_at(&mut world, "left").await.is_none());
    let item = world.site.get("/projects/code/items/one").await["item"].take();
    let text = item["pending"]["text"].as_str().unwrap();
    assert!(
        text.contains("컴퓨터의 메모리에 여유가 나기를 기다려요"),
        "{item}"
    );

    load_is(&world, "left", 60, 100.0, 600_000).await;
    plan_with(&world, &config, &both).await;
    let resumed = wake_at(&mut world, "left").await.unwrap();
    assert_eq!(resumed.channel, first.channel);
    assert_eq!(item_runs(&world, "code", "one").await.len(), 1);
    world.site.close().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_assigned_run_waits_when_load_rises_before_its_start_pg() {
    let both = ["left", "right"];
    let (mut world, config) = computers(&both).await;
    world.add("code", "one", "초안").await;
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["one"]).await, [at("left")]);
    for node in both {
        load_is(&world, node, 5, 20.0, 600_000).await;
    }
    assert!(wake_at(&mut world, "left").await.is_none());
    plan_with(&world, &config, &both).await;
    assert!(wake_at(&mut world, "left").await.is_none());
    world.waits("code", "one", "node_strained").await;
    load_is(&world, "right", 60, 20.0, 600_000).await;
    plan_with(&world, &config, &both).await;
    assert_eq!(placed(&world, &["one"]).await, [at("right")]);
    assert!(wake_at(&mut world, "left").await.is_none());
    assert!(wake_at(&mut world, "right").await.is_some());
    assert_eq!(item_runs(&world, "code", "one").await.len(), 1);
    world.site.close().await;
}

#[tokio::test]
async fn antigravity_prefers_project_cloud_over_ready_workers_pg() {
    let nodes = ["left", "right"];
    let world = World::with(|source| {
        let lab = &mut source["workspaces"]["lab"];
        lab["nodes"] = json!(nodes);
        lab["tools"]["agy_cloud"] = json!({"argv":["agy_cloud.py"]});
        lab["clouds"]["agy_mac"] = json!({
            "provider":"antigravity","tool":"agy_cloud","seats":1,
            "repos":["Owner/Repo"],"stages":["implement"]
        });
        source["projects"]["max_agent_runs"] = json!(2);
    })
    .await;
    let mut config = (*world.site.config).clone();
    crate::config::validate_config(&config).unwrap();
    assert!(
        config.workspaces["lab"]
            .cloud_tool_hash("agy_mac")
            .is_some()
    );
    config.cluster.enabled = true;
    install(config.clone());
    world.channels(json!({"antigravity":"4444"})).await;
    for node in nodes {
        ready_input_worker(&world.site.pool, node, "antigravity").await;
        load_is(&world, node, 60, 20.0, 600_000).await;
    }
    cloud_project(&world, "antigravity").await;
    for (id, issue) in [("one", 100), ("two", 101)] {
        add_cloud_item(&world, id, issue).await;
        plan_with(&world, &config, &nodes).await;
    }
    let placement = placed(&world, &["one", "two"]).await;
    assert_eq!(placement[0], at("cloud:agy_mac"));
    assert!(matches!(placement[1].as_deref(), Some("left" | "right")));
    world.site.close().await;
}

async fn cloud_project(world: &World, provider: &str) {
    world
        .shaped("code", json!({"agent":"lab-agent","provider":provider}), |body| {
            body["project"]["max_active_items"] = json!(8);
            body["project"]["private"] = json!(false);
            body["pipeline"]["stages"] = json!([{
                "id":"implement","name":"Implementation","run":{"agent":"writer","brief":"Create a file"},
                "timeout_min":30,"outputs":{"commit":"commit"}
            }]);
        })
        .await;
}

async fn add_cloud_item(world: &World, id: &str, issue: i64) {
    world.site.done("POST","/projects/code/items",json!({
        "id":id,"title":"Add file","body":"Add a plain text file.","repo":"Owner/Repo",
        "issue_number":issue,"priority":"1","acceptance":[{"id":"made","text":"File exists."}]
    })).await;
}

#[tokio::test]
async fn cloud_result_and_deadline_survive_runner_restart_pg() {
    for (provider, branch_result, scenario) in [
        ("claude", true, "widened"),
        ("codex", false, "revoked"),
        ("claude", true, "ok"),
        ("codex", false, "ok"),
        ("antigravity", false, "ok"),
        ("claude", true, "lost_start"),
        ("codex", true, "published"),
        ("claude", true, "wrong_branch"),
        ("claude", true, "wrong_base"),
        ("codex", true, "secret_in_message"),
        ("codex", false, "registered_marker"),
        ("claude", false, "failed"),
        ("codex", false, "timeout"),
        ("codex", false, "cancel"),
        ("claude", false, "unapproved"),
    ] {
        let mut world = World::with(|source| {
            source["workspaces"]["lab"]["nodes"] = json!(["left", "right"]);
            source["workspaces"]["lab"]["tools"]["cloud_adapter"] = json!({"argv":["cloud.py"]});
            source["workspaces"]["lab"]["clouds"]["sim"] = json!({
                "provider":provider,"tool":"cloud_adapter","seats":1,
                "repos":[if scenario=="unapproved" {"Owner/Other"} else {"Owner/Repo"}],"stages":["implement"]
            });
            source["projects"]["max_agent_runs"] = json!(1);
        }).await;
        world
            .channels(json!({"codex":"4343","antigravity":"4444"}))
            .await;
        let _repo = world.repository();
        let local = world.tools.path().join("repo");
        let remote = world.tools.path().join("cloud-origin.git");
        world::git(world.tools.path(), "init --bare -b main cloud-origin.git");
        let remote = remote.canonicalize().unwrap();
        world::git(
            &local,
            &format!(
                "config url.{}.insteadOf https://github.com/Owner/Repo.git",
                remote.display()
            ),
        );
        world::git(&local, "push origin HEAD:refs/heads/main");
        let baseline = world::git(&local, "worktree list --porcelain");
        let base = world::git(&local, "rev-parse HEAD");
        let script = world.file(
            "cloud.py",
            r#"#!/usr/bin/env python3
import json, pathlib, sys
here = pathlib.Path(__file__).resolve().parent
job = json.load(sys.stdin)
results = {}
for run in job["runs"]:
    key = f'cloud-{run["run_id"]}-{job["action"]}'
    with (here / (key + ".calls")).open("a", encoding="utf-8") as calls:
        calls.write(json.dumps(job) + "\n")
    accepted = here / ("cloud-" + run["run_id"] + ".accepted")
    if job["action"] == "start":
        accepted.touch()
    else:
        assert accepted.exists()
    answer = json.loads((here / (key + ".answer")).read_text())
    if answer.get("lose_response"):
        sys.exit(1)
    results[run["run_id"]] = answer
json.dump({"results":results}, sys.stdout)
"#,
        );
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = (*world.site.config).clone();
        config.cluster.enabled = true;
        install(config.clone());
        let config = Arc::new(config);
        for node in ["left", "right"] {
            ready_input_worker(&world.site.pool, node, provider).await;
            load_is(&world, node, 1, 100.0, 600_000).await;
        }
        cloud_project(&world, provider).await;
        add_cloud_item(&world, "one", 100).await;
        plan_with(&world, &config, &["left", "right"]).await;
        if scenario == "unapproved" {
            assert!(placed(&world, &["one"]).await[0].is_none());
            for node in ["left", "right"] {
                load_is(&world, node, 60, 20.0, 600_000).await;
            }
            plan_with(&world, &config, &["left", "right"]).await;
            let run = item_runs(&world, "code", "one").await.remove(0);
            assert!(
                ["left", "right"].contains(&run["node_id"].as_str().unwrap()),
                "{run}"
            );
            assert!(
                world
                    .calls(&format!("cloud-{}-start", run["id"].as_str().unwrap()))
                    .is_empty()
            );
            world.site.close().await;
            continue;
        }
        let run = item_runs(&world, "code", "one").await.remove(0);
        assert_eq!(run["node_id"], "cloud:sim");
        assert_eq!(run["state"], "reserved");
        add_cloud_item(&world, "queued", 101).await;
        plan_with(&world, &config, &["left", "right"]).await;
        assert!(placed(&world, &["queued"]).await[0].is_none());
        let id = run["id"].as_str().unwrap();
        let names = |action: &str| format!("cloud-{id}-{action}");
        let start = names("start");
        let check = names("check");
        let stop = names("stop");
        let handle = json!({"session":"fake-session","url":"https://cloud.example.org/run"});
        world.answers(
            &start,
            &if scenario == "lost_start" {
                json!({"lose_response":true})
            } else {
                json!({"handle":handle})
            },
        );
        world.node = "left";
        let left = world.runner();
        world.node = "right";
        let right = world.runner();
        let (a, b) = tokio::join!(left.round(&config), right.round(&config));
        for call in a.unwrap().1.into_iter().chain(b.unwrap().1) {
            call.await.unwrap();
        }
        drop((left, right));
        let calls = world.called(&start, 1).await;
        assert_eq!(calls[0]["runs"][0]["base"], base);
        assert_eq!(calls[0]["runs"][0]["repo"], "owner/repo");
        let branch = format!("claude/adk-{id}");
        assert_eq!(calls[0]["runs"][0]["branch"], branch);
        let given = calls[0].to_string();
        assert!(!given.contains(TOKEN) && !given.contains("127.0.0.1") && !given.contains("token"));
        let path = format!("/project-runs/{id}");
        let running = world.site.get(&path).await["run"].take();
        assert!(
            world
                .tools
                .path()
                .join(format!("cloud-{id}.accepted"))
                .is_file()
        );
        if scenario == "lost_start" {
            assert_eq!(running["state"], "consumed", "{running}");
            assert!(running["evidence"]["tool_intent"] == true && running["handle"].is_null());
        } else {
            assert_eq!(running["state"], "started", "{running}");
            assert_eq!(running["handle"]["session"], "fake-session");
        }
        assert!(running["deadline_at"].is_string());
        let worktrees = world.tools.path().join("worktrees");
        assert!(!worktrees.exists() && world.quiet());
        let due = "UPDATE stage_runs SET check_after=NOW()-INTERVAL '1 second' WHERE id=$1";
        world.answers(&check, &json!({"status":"pending","handle":handle}));
        world.sql(due, &run).await;
        let first_process = world.serve_node(SOON, false);
        let checked = world.reached(&check, 1).await;
        assert_eq!(checked[0]["runs"][0]["run_id"], id);
        if scenario == "lost_start" {
            assert!(checked[0]["runs"][0]["handle"].is_null());
        }
        let recovered = world
            .until(&path, "run", |r| {
                r["state"] == "started"
                    && r["check_after"].as_str().is_some_and(|at| {
                        at.parse::<DateTime<Utc>>().is_ok_and(|at| {
                            at > Utc::now() && at < Utc::now() + chrono::TimeDelta::minutes(3)
                        })
                    })
            })
            .await;
        drop(first_process);
        assert_eq!(recovered["handle"]["session"], "fake-session");
        assert_eq!(recovered["deadline_at"], running["deadline_at"]);
        let expected = if scenario == "failed" {
            world.answers(
                &check,
                &json!({"status":"failed","reason":"모의 실행 실패"}),
            );
            None
        } else if scenario == "timeout" {
            world
                .sql(
                    "UPDATE stage_runs SET deadline_at=NOW()-INTERVAL '1 second' WHERE id=$1",
                    &run,
                )
                .await;
            world.answers(&stop, &json!({"stopped":true}));
            None
        } else if scenario == "cancel" {
            world
                .site
                .done(
                    "POST",
                    "/projects/code/items/one/actions",
                    json!({"action":"cancel","reason":"Stop the run."}),
                )
                .await;
            world.answers(&stop, &json!({"stopped":false}));
            None
        } else if scenario == "wrong_branch" {
            world.answers(&check, &json!({"branch":"unrelated"}));
            None
        } else if branch_result {
            world::git(&local, &format!("switch -c fixture-result {base}"));
            if scenario == "wrong_base" {
                world::git(&local, "commit --allow-empty -m earlier");
            }
            std::fs::write(local.join("result.txt"), "result\n").unwrap();
            world::git(&local, "add result.txt");
            let marker = format!("ADK_CLOUD_RESULT {id} {{\"status\":\"ok\"}}");
            let marker = if scenario == "secret_in_message" {
                format!("token={base}\n\n{marker}")
            } else {
                marker
            };
            crate::services::git::GitCommand::new()
                .repo(&local)
                .args(["commit", "-m", &marker])
                .run_output()
                .unwrap();
            let commit = world::git(&local, "rev-parse HEAD");
            world::git(&local, &format!("push origin HEAD:refs/heads/{branch}"));
            world::git(&local, "switch main");
            world.answers(&check, &json!({"branch":branch}));
            Some(commit)
        } else {
            let diff = "diff --git a/result.txt b/result.txt\nnew file mode 100644\n--- /dev/null\n+++ b/result.txt\n@@ -0,0 +1 @@\n+let passed = token.len();\n";
            let diff = if scenario == "registered_marker" {
                let marker = format!("fixture-marker-{}", uuid::Uuid::new_v4());
                crate::utils::redact::register_known_secret(&marker);
                diff.replace("+let passed = token.len();", &format!("+{marker}"))
            } else {
                diff.to_owned()
            };
            world.answers(&check, &json!({"diff":diff,"report":{"status":"ok"}}));
            None
        };
        if scenario == "published" {
            let commit = expected.as_ref().unwrap();
            let uid = run["item_uid"]
                .as_str()
                .unwrap()
                .parse::<uuid::Uuid>()
                .unwrap();
            let item_branch = format!("refs/heads/project/one-{}", &uid.simple().to_string()[..8]);
            world::git(&local, &format!("push origin {commit}:{item_branch}"));
            let receipt =
                json!({"commit":commit,"report":{"status":"ok","outputs":{"commit":commit}}});
            sqlx::query("UPDATE stage_runs SET evidence=jsonb_set(evidence,'{cloud_result}',$2) WHERE id=$1 AND state='started'")
                .bind(id.parse::<uuid::Uuid>().unwrap()).bind(receipt).execute(&world.site.pool).await.unwrap();
        }
        if ["widened", "revoked"].contains(&scenario) {
            let mut changed = (*config).clone();
            let space = changed.workspaces.get_mut("lab").unwrap();
            let cloud = space.clouds.get_mut("sim").unwrap();
            cloud.seats = 2;
            cloud.repos.insert("Owner/Second".into());
            if scenario == "revoked" {
                cloud.repos.remove("Owner/Repo");
                world.answers(&stop, &json!({"stopped":true}));
            }
            install(changed);
        }
        world.sql(due, &run).await;
        let restarted = world.serve_node(SOON, false);
        let done = world.until(&path, "run", |r| r["state"] == "settled").await;
        drop(restarted);
        if !["ok", "published", "lost_start", "widened"].contains(&scenario) {
            assert_eq!(
                done["outcome"],
                if ["cancel", "revoked"].contains(&scenario) {
                    "cancelled"
                } else {
                    "errored"
                },
                "{done}"
            );
            assert!(done["evidence"]["error"].is_string(), "{done}");
            assert_eq!(
                world.calls(&stop).len(),
                if ["timeout", "cancel", "revoked"].contains(&scenario) {
                    1
                } else {
                    0
                }
            );
            assert_eq!(
                world.calls(&check).len(),
                if ["cancel", "revoked"].contains(&scenario) {
                    1
                } else {
                    2
                }
            );
            assert!(world::git(&remote, "for-each-ref refs/heads/project/").is_empty());
            assert_eq!(world.calls(&start).len(), 1);
            assert!(!worktrees.exists() && world.quiet());
            if scenario == "failed" {
                world
                    .site
                    .done(
                        "POST",
                        "/projects/code/items/queued/actions",
                        json!({"action":"cancel","reason":"No second item."}),
                    )
                    .await;
                world
                    .sql(
                        "UPDATE stage_runs SET settled_at=NOW()-INTERVAL '16 minutes' WHERE id=$1",
                        &run,
                    )
                    .await;
                world.node = "here";
                plan_with(&world, &config, &["left", "right"]).await;
                let runs = item_runs(&world, "code", "one").await;
                assert!(
                    runs.iter()
                        .all(|r| r["state"] == "settled" || r["node_id"] != "cloud:sim"),
                    "{runs:?}"
                );
                for node in ["left", "right"] {
                    load_is(&world, node, 60, 20.0, 600_000).await;
                }
                plan_with(&world, &config, &["left", "right"]).await;
                let retry = item_runs(&world, "code", "one").await.pop().unwrap();
                assert_ne!(retry["id"], run["id"]);
                assert_eq!(retry["input_digest"], run["input_digest"]);
                assert!(["left", "right"].contains(&retry["node_id"].as_str().unwrap()));
            }
            world.site.close().await;
            continue;
        }
        assert_eq!(done["outcome"], "passed", "{done}");
        let commit = done["outputs"][0]["outputs"]["commit"]["hash"]
            .as_str()
            .unwrap();
        assert_eq!(world::git(&local, &format!("rev-parse {commit}^")), base);
        if let Some(expected) = expected {
            assert_eq!(commit, expected);
        }
        let item = world.site.get("/projects/code/items/one").await["item"].take();
        let uid = item["uid"].as_str().unwrap().parse::<uuid::Uuid>().unwrap();
        assert_eq!(
            world::git(
                &remote,
                &format!(
                    "rev-parse refs/heads/project/one-{}",
                    &uid.simple().to_string()[..8]
                )
            ),
            commit
        );
        for call in world.runner().round(&config).await.unwrap().1 {
            call.await.unwrap();
        }
        assert_eq!(world.calls(&start).len(), 1);
        assert_eq!(
            world.calls(&check).len(),
            if scenario == "published" { 1 } else { 2 }
        );
        assert_eq!(
            world::git(&local, &format!("rev-list --count {base}..{commit}")),
            "1"
        );
        assert_eq!(item_runs(&world, "code", "one").await.len(), 1);
        assert!(!worktrees.exists());
        assert_eq!(world::git(&local, "worktree list --porcelain"), baseline);
        assert!(world.quiet());
        world.site.close().await;
    }
}

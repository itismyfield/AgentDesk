use super::world::{
    SOON, World, actual_lane_finished, actual_lane_maker, headless, registered_lanes,
};
use super::*;
use crate::db::projects::events;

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
